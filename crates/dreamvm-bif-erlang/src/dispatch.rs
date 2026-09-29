//! BIF registry and runtime dispatch table.
//!
//! [`BIF_REGISTRY`] is a lazy-initialized view of all `erlang:*` BIFs collected
//! via the active stateless `BifRegistration` inventory at first access.
//! Each `#[bif]`-annotated function emits an `inventory::submit!` that lands in
//! the linker-collected distributed slice; `BifTable::new` walks that slice to
//! build the merged dispatch table at VM startup.
//!
//! The `#[bif]` attribute is the single authoring surface for MFA wiring. It
//! generates `<name>_inner(arg1, ...) -> Result<Term, Exception>` (the raw
//! body), `<name>_cost(&arg1, ...) -> u32` (the cost function), and the
//! `<name>_shim` registry callback. The shim is submitted to inventory so each
//! BIF needs no hand-written registry entry.

use std::sync::LazyLock;

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{
    BifArgs, BifCostModel, BifRegistration, BifSchedule, BifVisibility, EmbeddedBifCostOverlay,
    ExceptionSpec, NativeAuthoringSurface, NativeCall, NativeCallInstallRejection, NativeOutcome,
    ResolvedBifCostProvenance,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::{
    BifCostModel, BifCostPole, BifRegistration, BifSchedule, BifVisibility, EmbeddedBifCostOverlay,
    Exception, NativeAuthoringSurface, ResolvedBifCostProvenance,
};
use dreamvm_term::{BifRef, BifResolver, BifSymbolizer};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{Pid, Term, VmIdentityDomain};
use erly_symbols::Atom;
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};
use sha2::{Digest, Sha256};

/// Result value for the narrow direct `erlang:++/2` dispatch helper.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub enum AppendOpDirectResult {
    /// The append result is the left operand already stored in `X[0]`.
    KeepLeft,
    /// The append result is a newly-built term that must be written to `X[0]`.
    Value(Term),
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::dirty_rustler_vm::{
    DirtyRustlerVm, RustlerDirtyBifFn, RustlerDirtyDispatch, RustlerDirtyRegistration,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::int_fast::IntFastOp;

const PROCESS_DICTIONARY_MFAS: &[(&str, &str, u32)] = &[
    ("erlang", "get", 0),
    ("erlang", "get", 1),
    ("erlang", "put", 2),
    ("erlang", "erase", 0),
    ("erlang", "erase", 1),
    ("erlang", "get_keys", 0),
    ("erlang", "get_keys", 1),
];

// No per-shim imports needed: shims are submitted to inventory by the #[bif]
// macro at compile time and collected at runtime via inventory::iter().

/// Build the `error:rust_panic` exception raised when [`BifTable::dispatch`]
/// catches a panic out of a BIF body.
///
/// Converts a caught BIF-body panic to the `rust_panic` reason atom and
/// `Class::Error`. The atom is cached in a `OnceLock` so repeated panics do not
/// re-intern it.
///
/// Shared with [`crate::process::ProcessBifTable::dispatch`], the sibling
/// process-context dispatch chokepoint, so both registry-shim paths produce
/// the identical `error:rust_panic` shape.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn rust_panic_exception() -> Exception {
    use std::sync::OnceLock;
    static RUST_PANIC: OnceLock<erly_symbols::Atom> = OnceLock::new();
    let atom = RUST_PANIC
        .get_or_init(|| {
            erly_symbols::Atom::from_utf8(b"rust_panic").expect("rust_panic is a valid ASCII atom")
        })
        .clone();
    Exception::error(Term::atom(atom))
}

/// Render a caught panic payload as a diagnostic string.
///
/// A caught BIF-body panic is reported here or nowhere: the daemon's panic hook
/// deliberately stays silent for a panic a caught-dispatch guard is about to
/// isolate (`docs/stewardship/resilience.md` P6), and `error:rust_panic` is a
/// bare atom that carries no message. Discarding the payload therefore left "a
/// DREAM bug happened somewhere" as the entire diagnostic, in both build
/// profiles.
///
/// `std` boxes a `&'static str` for `panic!("literal")` and a `String` for a
/// formatted `panic!("{}", ..)`; those are the only two shapes it produces.
/// Anything else came from [`std::panic::panic_any`] and has no string form.
///
/// Shared with [`crate::process::ProcessBifTable::dispatch_isolated`]'s
/// equivalent inline downcast so every registry-shim path names its panic the
/// same way.
fn panic_payload_message(payload: &(dyn std::any::Any + Send)) -> &str {
    payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("<non-string panic payload>")
}

/// Direct isolated entry for the `erlang:++/2` call_ext fast path.
///
/// The interpreter owns trace emission and policy scaling around this helper.
/// The helper returns the raw `len(arg1) / 32` reduction cost computed during
/// the append walk, so the direct path avoids the generic pre-dispatch
/// cost-function walk without changing the charge. Keeping the panic catch here
/// makes the direct path match [`BifTable::dispatch`] without routing through
/// the generic registry table.
///
/// # Errors
///
/// Returns `Err` with an `error:rust_panic` [`Exception`] (cost `0`) if the
/// underlying `stdlib::append_lists_metered_borrowed`
/// call panics; the panic is caught via `catch_unwind` so it cannot unwind
/// past this boundary and take the scheduler thread down with it.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn dispatch_append_op_direct(
    list1: &Term,
    list2: &Term,
) -> Result<(AppendOpDirectResult, u32), (Exception, u32)> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        crate::stdlib::append_lists_metered_borrowed(list1, list2)
    })) {
        Ok(result) => result.map(|(result, raw_cost)| {
            let result = match result {
                crate::stdlib::AppendBorrowedResult::KeepLeft => AppendOpDirectResult::KeepLeft,
                crate::stdlib::AppendBorrowedResult::Value(term) => {
                    AppendOpDirectResult::Value(term)
                }
            };
            (result, raw_cost)
        }),
        Err(payload) => {
            tracing::error!(
                panic = panic_payload_message(&*payload),
                "BIF body panicked during direct erlang:++/2 dispatch; isolated to \
                 error:rust_panic so the scheduler thread and VM survive."
            );
            Err((rust_panic_exception(), 0))
        }
    }
}

// ---------------------------------------------------------------------------
// BifFn
// ---------------------------------------------------------------------------

#[cfg(feature = "term-heap-kernel-migration")]
pub use dreamvm_bif_traits::BifFn;
/// The v0.2 BIF function pointer type.
///
/// Wraps the `_inner` function generated by `#[bif]` in a `&[Term]`
/// -> `Result<Term, Exception>` shim. Reduction cost is carried separately
/// in [`BifEntry::cost_model`] and applied by the dispatch loop.
///
/// The interner parameter from v0.1 is gone: all BIF bodies that need atom-
/// valued exception reasons use `Exception::badarith_no_interner()` and
/// siblings, which cache the atom via `OnceLock`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use dreamvm_error::BifFn;

// ---------------------------------------------------------------------------
// Per-arity shims
//
// Each shim extracts args from `&[Term]` and calls the corresponding `_inner`
// function. Debug-asserts guard arg count; the interpreter always passes the
// right arity since the BIF was registered at the correct arity.
// ---------------------------------------------------------------------------

// --- stdlib BIFs ---

// --- time + unique_integer BIFs needed by Phoenix LiveView mount (B4) ---
// System.system_time/1 and System.unique_integer/1 route here. See
// `crate::stdlib` time-BIF section.

// --- counters:* BIFs needed by Phoenix LiveView HEEx engine (B4) ---
// counters:new/2, get/2, add/3, sub/3, put/3, info/1. See `crate::counters`.

// --- list operators surfaced as call_ext targets by OTP stdlib (G1d) ---
// supervisor / proc_lib emit `call_ext erlang:++/2` rather than the bif2
// shape for list concat. erlang:--/2 is added for symmetry.

// logger:* and error_logger:* moved to the real `dreamvm-logging` backend in
// v0.5 B3. The v0.4 no-op stubs (allow/2 -> false, macro_log/* -> ok,
// error_logger:get_format_depth/0 -> unlimited) that lived here are gone; the
// `dreamvm-logging` registry now owns those MFAs and is aggregated into the
// merged BIF table by `dreamvm::build_bif_table`.

// --- io:format / io:fwrite (B.7) ------------------------------------------
// Phoenix logging, OTP crash reports, and ordinary debugging route through
// these. The `_inner` bodies format the term and write to stdout/stderr,
// returning `ok`. See `crate::io_format`.

// --- string / charlist / iolist conversion BIFs (v0.5 Phase 2 gap-fill) ---

// --- code-loading pipeline (v0.5 Phase 2 gap-fill batch 4) ----------------
// Pure (parse + inspect only; no scheduler state). See `crate::stdlib` for
// body documentation and OTP citations.

// --- phash2 (B.6) ---------------------------------------------------------
// The canonical OTP portable hash. Maps, ETS partitioning, and user code
// depend on its exact values. See `crate::phash2`.

// --- term_to_binary / binary_to_term (B.5) --------------------------------
// The external-term-format codec. The conversion + codec live in dreamvm-etf
// (layer 5). See `crate::term_to_binary`.

// --- erlang:binary_part/{2,3} ---------------------------------------------

// --- erlang:binary_to_atom / atom_to_binary -------------------------------

// --- erts_internal:list_to_integer/2 --------------------------------------

// --- erlang:dt_* dynamic-tracing tag BIFs (Phase 5) -----------------------

// --- binary:* (Phase 5 iter 1) --------------------------------------------

// --- math:* shims (v0.5 Phase 5 substrate; see math_mod doc-comment).
// --- re:compile / re:run / re:inspect -------------------------------------

// --- unicode:characters_to_list -------------------------------------------

// ---------------------------------------------------------------------------
// BifEntry
// ---------------------------------------------------------------------------

/// A single BIF registration entry.
///
/// Type alias for the active stateless registration, which is submitted to the
/// inventory by each compatible `#[bif]`-annotated function.
/// Kept as a named type here for backward compatibility with test code that
/// references `BifEntry` directly.
pub type BifEntry = BifRegistration;

// ---------------------------------------------------------------------------
// BIF_REGISTRY
// ---------------------------------------------------------------------------

/// Lazy view of all registered BIFs collected from the inventory.
///
/// Populated on first access by walking
/// `inventory::iter::<BifRegistration>()`, which collects
/// every `inventory::submit!{ BifRegistration { ... } }` emitted by
/// `#[bif]`-annotated functions across all linked crates.
///
/// The view preserves linker inventory order. `BifTable` sorts the same
/// registrations by descriptor identity before assigning `BifRef` values, so
/// separately linked executables with the same inventory share one index map.
///
/// Primarily kept for backward compatibility with test helpers that iterate
/// over all registered BIFs in the linked binary. Production code should use
/// `BifTable`. Note that in the `dreamvm-bif-erlang` test binary only the
/// erlang crate's BIFs are linked; in production all crates appear here.
pub static BIF_REGISTRY: LazyLock<Vec<BifEntry>> =
    LazyLock::new(|| inventory::iter::<BifRegistration>().copied().collect());

/// SHA-256 fingerprint of one exact dense callable BIF inventory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BifAbiFingerprint([u8; 32]);

impl BifAbiFingerprint {
    /// Borrow the canonical fingerprint bytes.
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

/// Why a BIF table cannot produce its canonical dense ABI fingerprint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum BifAbiFingerprintError {
    /// A dense BIF index has no corresponding table row.
    #[error("static BIF table has no entry at dense index {index}")]
    MissingDenseEntry {
        /// Missing dense index.
        index: usize,
    },
}

/// Typed failure at the selected stateless dispatch boundary.
///
/// Resident BIF exceptions remain [`NativeOutcome::Except`]. These faults are
/// implementation-contract failures that cannot be represented as a BEAM
/// value without either fabricating a terminal or overwriting one already
/// staged by the callback.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug, thiserror::Error)]
pub enum StatelessDispatchFault {
    /// A process-pole sentinel reached stateless dispatch.
    #[error("process BIF sentinel {index} reached selected stateless dispatch")]
    ProcessBifSentinel {
        /// Raw sentinel index.
        index: u32,
    },
    /// A dense handle has no registration row.
    #[error(
        "BifRef({index}) has no selected stateless entry (inventory {inventory_len}, extensions {extension_len})"
    )]
    MissingEntry {
        /// Missing dense index.
        index: u32,
        /// Inventory row count.
        inventory_len: usize,
        /// Extension row count.
        extension_len: usize,
    },
    /// A dynamic cost callback panicked.
    #[error("selected stateless cost callback for BifRef({index}) panicked")]
    CostCallbackPanicked {
        /// Dense BIF index.
        index: u32,
    },
    /// A callback returned an outcome inconsistent with terminal installation.
    #[error(
        "selected stateless BifRef({index}) returned {outcome} with terminal_installed={terminal_installed}"
    )]
    OutcomeContract {
        /// Dense BIF index.
        index: u32,
        /// Returned outcome family.
        outcome: &'static str,
        /// Whether a synchronous terminal was already staged.
        terminal_installed: bool,
    },
    /// A callback panicked after staging a terminal that cannot be overwritten.
    #[error("selected stateless BifRef({index}) panicked after staging a terminal")]
    PanicAfterTerminal {
        /// Dense BIF index.
        index: u32,
    },
    /// Panic isolation could not stage the resident `rust_panic` exception.
    #[error(
        "selected stateless BifRef({index}) panic exception installation failed: {rejection:?}"
    )]
    PanicExceptionInstall {
        /// Dense BIF index.
        index: u32,
        /// Exact terminal-installation rejection.
        rejection: NativeCallInstallRejection,
    },
}

// ---------------------------------------------------------------------------
// BifTable
// ---------------------------------------------------------------------------

/// The runtime BIF dispatch table.
///
/// Base index for process-BIF sentinel [`BifRef`] values.
///
/// Process BIFs registered via [`BifTable::extend_process_bif_resolver`] are
/// assigned indices in the range
/// `[PROCESS_BIF_SENTINEL_BASE, PROCESS_BIF_SENTINEL_BASE + N)`.
/// These indices are placed in a separate lookup map that
/// [`BifTable::resolve_bif`] and [`BifResolver::resolve_process_bif_index`]
/// consult but [`BifTable::lookup`] does NOT. This keeps process BIFs out of
/// the static `BifFn` dispatch path while allowing direct bytecode call sites
/// to cache the `ProcessBifTable` slot.
///
/// If dispatch of a sentinel index is ever attempted (e.g. via a future
/// `gc_bif*` opcode for a process BIF), `BifTable::dispatch` panics with a
/// diagnostic.
pub(crate) const PROCESS_BIF_SENTINEL_BASE: u32 = u32::MAX / 2;

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[derive(Clone)]
struct RustlerDirtySideState {
    companions: Vec<Option<RustlerDirtyBifFn>>,
    vm: Option<std::sync::Arc<DirtyRustlerVm>>,
}

/// Nested module -> function -> arity index over the registered BIFs.
///
/// Keys are the registrations' own `&'static str` names, so probes from
/// borrowed name views allocate nothing. A hit costs three hashes; a miss
/// stops after the first absent module, function, or arity component.
type MfaIndex = HashMap<&'static str, HashMap<&'static str, HashMap<u32, BifRef>>>;

/// Insert one MFA, returning the previous handle when the triple was already
/// registered.
fn mfa_index_insert(
    index: &mut MfaIndex,
    module: &'static str,
    function: &'static str,
    arity: u32,
    bif: BifRef,
) -> Option<BifRef> {
    index
        .entry(module)
        .or_default()
        .entry(function)
        .or_default()
        .insert(arity, bif)
}

/// Resolve one MFA from borrowed name views.
fn mfa_index_get(index: &MfaIndex, module: &str, function: &str, arity: u32) -> Option<BifRef> {
    index.get(module)?.get(function)?.get(&arity).copied()
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn resolve_registration_cost(
    overlay: EmbeddedBifCostOverlay,
    registration: &BifRegistration,
) -> (dreamvm_error::BifCostModel, ResolvedBifCostProvenance) {
    let resolved = overlay.resolve(
        BifCostPole::Stateless,
        registration.module,
        registration.function,
        registration.arity,
        registration.native_impl,
        registration.origin,
        registration.cost_model,
        registration.cost_metadata,
    );
    (resolved.model, resolved.provenance)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn resolve_registration_cost(
    overlay: EmbeddedBifCostOverlay,
    registration: &BifRegistration,
) -> (BifCostModel, ResolvedBifCostProvenance) {
    let resolved = dreamvm_bif_traits::resolve_bif_cost(
        overlay,
        registration.module,
        registration.function,
        registration.arity,
        registration.native_impl,
        registration.origin,
        registration.cost_model,
        registration.cost_metadata,
    );
    (resolved.model, resolved.provenance)
}

/// BIF dispatch table built from the inventory-collected BIF registrations
/// (all `#[bif]`-annotated functions in linked crates), plus any additional
/// entries registered at runtime via [`BifTable::extend_entries`].
///
/// `BifRef` indices 0..N are assigned to inventory-collected entries in
/// canonical descriptor order; indices N..M are assigned to extension entries.
/// The combined length is `self.entries.len() + self.ext.len()`.
///
/// Maps `(module, function, arity)` MFA triples to [`BifRef`] handles;
/// resolves handles back to the entry and dispatches function calls.
///
/// The MFA index is nested module -> function -> arity rather than keyed on a
/// flat `(String, String, u32)` tuple. A tuple key cannot be probed from
/// borrowed `&str` name views, so every [`BifTable::lookup`] would have to
/// build the key by copying both names onto the heap first -- two allocations
/// on the hottest opcode path in the VM, since `call_ext` to ordinary Erlang
/// code probes this table and misses. Nesting `&'static str` maps (the
/// registration names are already `'static`) makes the probe allocation-free.
#[derive(Clone)]
pub struct BifTable {
    by_mfa: MfaIndex,
    /// Loader-only index for native rows that may replace local NIF stubs.
    ///
    /// Public rows appear in both indexes. `PrivateNif` rows appear only
    /// here, so the loader can bind the containing module's `nif_start` while
    /// external and dynamic MFA dispatch remain on `by_mfa`.
    nif_by_mfa: MfaIndex,
    /// All inventory-collected BIF entries. Indexed by BifRef (0..N).
    /// Owned so dispatch is O(1) by index without re-visiting the inventory.
    entries: Vec<BifRegistration>,
    /// Construction-time resolution result parallel to `entries`.
    entry_cost_provenance: Vec<ResolvedBifCostProvenance>,
    /// Runtime-added entries (from [`BifTable::extend_entries`]), indexed at N..M.
    ///
    /// Extensions use the same complete descriptor as inventory entries. This
    /// keeps capability, declaration provenance, scheduling, charge ownership,
    /// and executable cost models available regardless of how the linker made
    /// the body reachable.
    ext: Vec<BifRegistration>,
    /// Construction-time resolution result parallel to `ext`.
    ext_cost_provenance: Vec<ResolvedBifCostProvenance>,
    /// Embedded overlay retained only so later structured extensions and the
    /// sibling process/env table resolve against the same reviewed rows.
    cost_overlay: EmbeddedBifCostOverlay,
    /// Construction-time capability set used for structured extensions.
    enabled_capabilities: Vec<String>,
    /// Resolver-only index for process-context BIFs.
    ///
    /// Not consulted by [`BifTable::lookup`] (runtime dispatch); only by
    /// [`BifTable::resolve_bif`] (IR lowering). Indices are in the sentinel
    /// range starting at [`PROCESS_BIF_SENTINEL_BASE`].
    process_resolver: HashMap<(String, String, u32), BifRef>,
    /// Canonical inverse of `process_resolver`, indexed by sentinel offset.
    ///
    /// Artifact symbolization must not search the hash map: iteration order is
    /// deliberately unspecified. This vector is populated by the same ordered
    /// registry walk that assigns sentinel offsets, so one handle has exactly
    /// one canonical MFA or no symbol at all.
    process_symbols: Vec<(String, String, u32)>,
    /// Pre-computed set of [`BifRef`] handles for the process-dictionary BIFs.
    ///
    /// Populated at construction time from the known pdict MFAs:
    /// `erlang:get/{0,1}`, `erlang:put/2`, `erlang:erase/{0,1}`,
    /// `erlang:get_keys/{0,1}`. All seven have profile-native `#[bif]`
    /// registrations (see the pdict section in `stdlib.rs`), so the canonical
    /// set is complete; an MFA missing from the inventory emits a
    /// `tracing::warn!` at startup.
    ///
    /// Used by [`BifTable::is_pdict_bif`], which the interpreter's
    /// `gc_bif{1,2,3}` paths query to assert that no pdict op ever arrives
    /// via a gc_bif opcode (OTP's `bif.tab` classifies none of them as
    /// `gcbif`; misrouting here is a latent correctness bug).
    pdict_bifs: HashSet<BifRef>,
    /// Per-inventory-`BifRef` classification of the small-integer arithmetic /
    /// comparison fast path (A2). Indexed by `BifRef::index()`, sized to the
    /// inventory length; `ext` BIFs (index >= `entries.len()`) are never
    /// arithmetic and read as `None` via the bounds check in
    /// [`BifTable::int_fast_op`].
    ///
    /// Computed once at construction from each entry's MFA via
    /// [`IntFastOp::classify`]. The interpreter's `op_gc_bif1`/`op_gc_bif2`
    /// arms consult this to skip the slice-build + indirect call + shim
    /// re-clone when both operands are small integers; see
    /// [`crate::int_fast`].
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    int_fast_ops: Vec<Option<IntFastOp>>,
    /// Native BIFs whose unchanged BEAM wrapper must commit before dispatch.
    ///
    /// This is populated once, after the canonical table has received every
    /// extension, from the validated NIF-interception registry. Dispatch reads
    /// it by [`BifRef`]; it never probes the code path to infer policy from a
    /// file that happens to be present.
    wrapper_required_bifs: Vec<u8>,
    /// Admission-aware companions parallel to `entries` + `ext`.
    ///
    /// `None` preserves a zero-allocation fast path in binaries that link no
    /// Rustler dirty NIF. When present, unmarked slots remain `None`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    rustler_dirty: Option<Box<RustlerDirtySideState>>,
}

impl BifTable {
    /// Iterate the exact public MFA surface admitted by this table.
    ///
    /// The iterator follows the private nested index and therefore promises no
    /// persistent order. Construction-time consumers that assign positions
    /// must sort the canonical identities before publication.
    #[doc(hidden)]
    pub fn iter_native_mfas(&self) -> impl Iterator<Item = (&str, &str, u32)> + '_ {
        self.by_mfa.iter().flat_map(|(module, functions)| {
            functions.iter().flat_map(move |(function, arities)| {
                arities
                    .keys()
                    .map(move |arity| (*module, *function, *arity))
            })
        })
    }

    /// Build the dispatch table by walking
    /// the active stateless `inventory::iter::<BifRegistration>()`.
    ///
    /// Collects every `inventory::submit!{ BifRegistration { ... } }` emitted
    /// by `#[bif]`-annotated functions in all linked crates, sorts descriptors
    /// by stable identity, assigns each a sequential `BifRef` index, and
    /// inserts it into the MFA lookup map.
    ///
    /// Also pre-computes the private process-dictionary BIF set by looking up each of the
    /// known pdict MFAs. All seven are registered, so the lookups always
    /// succeed; an MFA missing from the registry is skipped with a
    /// `tracing::warn!` so a registration regression or a future OTP bump
    /// that adds a new pdict BIF surfaces at startup rather than silently
    /// passing the `is_pdict_bif` check as false.
    ///
    /// # Panics
    ///
    /// Panics (always-on, not debug-only) if the same MFA appears twice in the
    /// inventory: a duplicate registration is a build-time invariant violation.
    pub fn new() -> Self {
        // No capabilities enabled: only unconditional (`capability: None`) BIFs
        // are admitted, so a default/production table carries no capability-gated
        // surface. This is the byte-identical pre-ADR-0036 table.
        Self::with_capabilities(&[])
    }

    /// Build a BIF table admitting the unconditional BIFs plus every
    /// capability-gated BIF whose tag is in `enabled`.
    ///
    /// A capability-tagged BIF (`#[bif(capability = "...")]`) whose tag is not
    /// in `enabled` is left out of `by_mfa`, the name-to-`BifRef` map that
    /// `call_ext` lowering and `function_exported/3` consult, so it is
    /// unresolvable and absent, not merely erroring, on a production VM (whose
    /// enabled set is empty). Its `entries` slot is still reserved so the
    /// `BifRef` index space is identical across VMs with different capability
    /// sets: a `BifRef` is resolved at lowering time and dispatched against a
    /// possibly-different VM's table, so shifting indices would misdispatch.
    pub fn with_capabilities(enabled: &[&str]) -> Self {
        Self::with_capabilities_and_cost_overlay(enabled, EmbeddedBifCostOverlay::EMPTY)
    }

    /// Build a BIF table and resolve eligible source-default costs against an
    /// executable-embedded overlay.
    ///
    /// Resolution happens once for inventory rows here and once for any later
    /// [`Self::extend_entries`] row when it is appended. Dispatch reads only
    /// the resolved model stored in the slot; it never searches this overlay.
    ///
    /// # Panics
    ///
    /// Panics (always-on, not debug-only) if the same admitted `(module,
    /// function, arity)` appears twice in the `inventory::iter::<BifRegistration>()`
    /// walk: a duplicate registration is a build-time invariant violation.
    pub fn with_capabilities_and_cost_overlay(
        enabled: &[&str],
        cost_overlay: EmbeddedBifCostOverlay,
    ) -> Self {
        cost_overlay.validate();
        #[cfg(feature = "term-heap-kernel-migration")]
        let _stateless_inventory_link_anchor = crate::selected_stateless_bif_link_anchor();
        // Assign `BifRef` indices from the FULL inventory, so every BIF's index
        // is the same regardless of which capabilities are enabled: a module
        // lowered against one VM's table dispatches correctly against another's
        // (`BifRef` is resolved at lowering time). The capability filter gates
        // only `by_mfa` -- the name->ref resolution that lowering and
        // `function_exported/3` consult -- so a tagged-but-not-enabled BIF is
        // unresolvable (absent) without shifting any other BIF's index.
        let mut raw: Vec<&'static BifRegistration> = inventory::iter::<BifRegistration>().collect();
        raw.sort_unstable_by_key(|registration| {
            (
                registration.module,
                registration.function,
                registration.arity,
                registration.capability,
                registration.visibility,
                registration.native_impl,
                registration.origin,
            )
        });
        let mut by_mfa = MfaIndex::default();
        let mut nif_by_mfa = MfaIndex::default();
        let enabled_capabilities: Vec<String> =
            enabled.iter().map(|tag| (*tag).to_string()).collect();
        let mut entries = Vec::with_capacity(raw.len());
        let mut entry_cost_provenance = Vec::with_capacity(raw.len());
        for (idx, reg) in raw.iter().enumerate() {
            let bif_ref = BifRef::new(idx as u32);
            let admitted = match reg.capability {
                None => true,
                Some(tag) => enabled.contains(&tag),
            };
            if admitted {
                if mfa_index_insert(
                    &mut nif_by_mfa,
                    reg.module,
                    reg.function,
                    reg.arity,
                    bif_ref,
                )
                .is_some()
                {
                    panic!(
                        "duplicate BIF registration in inventory for {}:{}/{} at index {idx}",
                        reg.module, reg.function, reg.arity,
                    );
                }
                if reg.visibility == BifVisibility::Public {
                    mfa_index_insert(&mut by_mfa, reg.module, reg.function, reg.arity, bif_ref);
                }
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            assert!(
                matches!(reg.cost_metadata.schedule, BifSchedule::Normal),
                "selected stateless registration rejects dirty BIF {}:{}/{}",
                reg.module,
                reg.function,
                reg.arity,
            );
            let (resolved_model, resolved_provenance) =
                resolve_registration_cost(cost_overlay, reg);
            entries.push(BifRegistration {
                module: reg.module,
                function: reg.function,
                arity: reg.arity,
                cost_model: resolved_model,
                func: reg.func,
                cost_metadata: reg.cost_metadata,
                capability: reg.capability,
                visibility: reg.visibility,
                native_impl: reg.native_impl,
                origin: reg.origin,
            });
            entry_cost_provenance.push(resolved_provenance);
        }

        // Pre-compute the pdict BifRef set. These are the MFAs that the
        // interpreter intercepts via its pdict path; gc_bif{1,2,3} assert
        // none of them arrive via a gc_bif opcode.
        //
        // All seven pdict MFAs have #[bif] registrations (stdlib.rs pdict
        // section), so the warn arm below is dead on a healthy build. It
        // stays as a guard: a registration regression or a future OTP bump
        // that adds a pdict BIF must be visible, not silently absent from
        // the is_pdict_bif set.
        let mut pdict_bifs = HashSet::default();
        pdict_bifs.reserve(PROCESS_DICTIONARY_MFAS.len());
        for &(module, function, arity) in PROCESS_DICTIONARY_MFAS {
            match mfa_index_get(&by_mfa, module, function, arity) {
                Some(bif_ref) => {
                    pdict_bifs.insert(bif_ref);
                }
                None => {
                    tracing::warn!(
                        module,
                        function,
                        arity,
                        "pdict BIF {module}:{function}/{arity} is not registered in the \
                         inventory; is_pdict_bif will return false for it -- check for a \
                         missing #[bif] registration or a future OTP-version bump"
                    );
                }
            }
        }

        // Pre-compute the small-integer fast-path classification per inventory
        // BifRef (A2). Each entry's MFA either has a trivial `Int op Int`
        // inline form (arithmetic / comparison) or `None`. Built once here so
        // the hot dispatch path is a single indexed read, never an MFA lookup.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let int_fast_ops: Vec<Option<IntFastOp>> = entries
            .iter()
            .map(|e| IntFastOp::classify(e.module, e.function, e.arity))
            .collect();

        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let linked_companions: Vec<&'static RustlerDirtyRegistration> =
            inventory::iter::<RustlerDirtyRegistration>().collect();
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let rustler_dirty_companions = if linked_companions.is_empty() {
            None
        } else {
            let mut companions = vec![None; entries.len()];
            let mut indices = HashMap::default();
            for (index, entry) in entries.iter().enumerate() {
                indices.insert((entry.module, entry.function, entry.arity), index);
            }
            for companion in linked_companions {
                let key = (companion.module, companion.function, companion.arity);
                let index = *indices.get(&key).unwrap_or_else(|| {
                    panic!(
                        "Rustler dirty companion has no BIF registration for {}:{}/{}",
                        companion.module, companion.function, companion.arity,
                    )
                });
                let entry = &entries[index];
                assert!(
                    entry.cost_metadata.authoring_surface == NativeAuthoringSurface::Rustler
                        && matches!(
                            entry.cost_metadata.schedule,
                            BifSchedule::DirtyCpu | BifSchedule::DirtyIo
                        ),
                    "Rustler dirty companion targets non-Rustler or normal BIF {}:{}/{}",
                    companion.module,
                    companion.function,
                    companion.arity,
                );
                assert!(
                    std::ptr::fn_addr_eq(entry.func, companion.base_func),
                    "Rustler dirty companion base function mismatch for {}:{}/{}",
                    companion.module,
                    companion.function,
                    companion.arity,
                );
                assert_eq!(
                    entry.native_impl, companion.native_impl,
                    "Rustler dirty companion native owner mismatch for {}:{}/{}",
                    companion.module, companion.function, companion.arity,
                );
                assert_eq!(
                    entry.origin, companion.origin,
                    "Rustler dirty companion origin mismatch for {}:{}/{}",
                    companion.module, companion.function, companion.arity,
                );
                assert!(
                    companions[index].replace(companion.func).is_none(),
                    "duplicate Rustler dirty companion for {}:{}/{}",
                    companion.module,
                    companion.function,
                    companion.arity,
                );
            }
            for (index, entry) in entries.iter().enumerate() {
                assert!(
                    !is_rustler_dirty_registration(entry) || companions[index].is_some(),
                    "Rustler dirty BIF has no admission companion for {}:{}/{}",
                    entry.module,
                    entry.function,
                    entry.arity,
                );
            }
            Some(Box::new(RustlerDirtySideState {
                companions,
                vm: None,
            }))
        };

        Self {
            by_mfa,
            nif_by_mfa,
            entries,
            entry_cost_provenance,
            ext: Vec::new(),
            ext_cost_provenance: Vec::new(),
            cost_overlay,
            enabled_capabilities,
            process_resolver: HashMap::default(),
            process_symbols: Vec::new(),
            pdict_bifs,
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            int_fast_ops,
            wrapper_required_bifs: Vec::new(),
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            rustler_dirty: rustler_dirty_companions,
        }
    }

    /// Bind the exact VM state used by admitted Rustler dirty companions.
    ///
    /// Each scheduler construction calls this before the table is shared,
    /// replacing any binding inherited from a cloned template. This
    /// public-but-hidden method is trusted runtime assembly, not part of the
    /// Rustler or `dreamvm-native` authoring surfaces.
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn bind_rustler_dirty_vm(
        &mut self,
        atom_table: std::sync::Arc<dreamvm_atom_table::AtomTable>,
        export_lookup: std::sync::Arc<dyn dreamvm_bif_traits::ExportLookup>,
        identity_domain: VmIdentityDomain,
    ) {
        let Some(state) = self.rustler_dirty.as_mut() else {
            return;
        };
        // BifTable is Clone: each Scheduler construction must replace any VM
        // Arc retained by the cloned template with that scheduler's exact
        // state. Retaining the old binding would cross VM authority.
        state.vm = Some(crate::dirty_rustler_vm::bind(
            atom_table,
            export_lookup,
            identity_domain,
        ));
    }

    /// Bind scheduler-owned process queries for admitted Rustler dirty calls.
    ///
    /// Runtime assembly calls this after the scheduler query channel exists
    /// but before the table is shared. It adds caller-domain and read-only
    /// process authority without moving a process environment or process-table
    /// borrow to a worker.
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn bind_rustler_dirty_process_queries(
        &mut self,
        queries: std::sync::Arc<dyn crate::dirty_rustler_vm::RustlerDirtyProcessQueries>,
    ) {
        let Some(state) = self.rustler_dirty.as_mut() else {
            return;
        };
        let vm = state
            .vm
            .as_mut()
            .expect("dirty Rustler VM state must bind before process queries");
        crate::dirty_rustler_vm::bind_process(vm, queries);
    }

    /// Bind scheduler-owned process effects for admitted Rustler dirty calls.
    ///
    /// This is a separate assembly step from read queries so neither
    /// capability implies the other. Runtime assembly calls it before the
    /// table is shared and supplies only the typed synchronous NIF-send route.
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn bind_rustler_dirty_process_effects(
        &mut self,
        effects: std::sync::Arc<dyn crate::dirty_rustler_vm::RustlerDirtyProcessEffects>,
    ) {
        let Some(state) = self.rustler_dirty.as_mut() else {
            return;
        };
        let vm = state
            .vm
            .as_mut()
            .expect("dirty Rustler VM state must bind before process effects");
        crate::dirty_rustler_vm::bind_process_effects(vm, effects);
    }

    /// Mark every currently registered BIF in `module` as wrapper-required.
    ///
    /// Call this only after all [`Self::extend_entries`] operations. The canonical
    /// builder applies the modules from the validated NIF-interception
    /// registry as its final table-construction step. Keeping the policy on
    /// `BifRef` makes dispatch a single indexed byte read rather than an MFA
    /// lookup or code-path scan.
    pub fn require_wrapper_module(&mut self, module: &str) {
        self.wrapper_required_bifs
            .resize(self.entries.len() + self.ext.len(), 0);
        let Some(functions) = self.by_mfa.get(module) else {
            return;
        };
        let refs: Vec<BifRef> = functions
            .values()
            .flat_map(|arities| arities.values().copied())
            .collect();
        for bif in refs {
            self.wrapper_required_bifs[bif.index() as usize] = 1;
        }
    }

    /// Mark Rustler-authored BIFs owned by one native crate and module as
    /// wrapper-required.
    ///
    /// Rustler's `init!` compatibility declaration is module-keyed, but a
    /// different linked crate may register a DREAM-native BIF under the same
    /// BEAM module. Runtime assembly uses this exact-owner form so the Rustler
    /// load transaction gates only the declaring crate's Rustler functions.
    /// DREAM-native BIFs emitted by that same crate remain independent.
    #[doc(hidden)]
    pub fn require_wrapper_module_owner(&mut self, module: &str, native_impl: &str) {
        self.wrapper_required_bifs
            .resize(self.entries.len() + self.ext.len(), 0);
        let refs: Vec<BifRef> = self
            .by_mfa
            .get(module)
            .into_iter()
            .flat_map(|functions| functions.values())
            .flat_map(|arities| arities.values().copied())
            .collect();
        for bif in refs {
            let Some(entry) = self.entry_view(bif) else {
                continue;
            };
            if entry.native_impl == native_impl
                && entry.cost_metadata.authoring_surface == NativeAuthoringSurface::Rustler
            {
                self.wrapper_required_bifs[bif.index() as usize] = 1;
            }
        }
    }

    /// Whether `bif` requires its unchanged BEAM wrapper to load first.
    #[inline]
    pub fn requires_wrapper(&self, bif: BifRef) -> bool {
        self.wrapper_required_bifs
            .get(bif.index() as usize)
            .is_some_and(|required| *required != 0)
    }

    /// Return `true` if `bif` is one of the process-dictionary BIFs.
    ///
    /// The set is computed once at [`BifTable::new`] from the seven canonical
    /// inventory rows. Structured extensions do not acquire process-dictionary
    /// authority. An inventory MFA missing from the registry emits a startup
    /// warning.
    ///
    /// Selected interpreter dispatch uses this exact registered set to route
    /// `bif{0,1,2}`, external calls, and dynamic direct-MFA calls through the
    /// process-owned resident holder. The `gc_bif` routes reject any member as
    /// an invalid opcode classification because OTP marks none as `gcbif`.
    pub fn is_pdict_bif(&self, bif: BifRef) -> bool {
        self.pdict_bifs.contains(&bif)
    }

    /// Return `true` if `bif` MAY return [`dreamvm_error::NativeOutcome::Trap`]
    /// -- an async BIF that SUSPENDS the calling process (parking it until a
    /// future resolves) rather than returning synchronously.
    ///
    /// Used by the JIT (`dreamvm-jit-cranelift`) to keep any `bif`/`gc_bif`
    /// opcode whose BIF can trap INTERPRETER-ONLY (#208): a JIT shim cannot
    /// carry a `TrapFuture` across the C ABI, and only the interpreter has the
    /// suspend/resume machinery (`InterpError::Trapped`).
    ///
    /// Dirty scheduling metadata is complete by construction. The remaining
    /// normal-scheduler set is conservative and source-verified. The JIT's
    /// `shim_bif1`/`shim_bif2` additionally degrades a missed `Trap` to a
    /// deopt-to-interpreter.
    pub fn bif_may_trap(&self, bif: BifRef) -> bool {
        let Some(view) = self.entry_view(bif) else {
            return false;
        };
        // Dirty registrations always return a Trap whose worker runs off the
        // ordinary scheduler thread. DREAM-native dirty work is cancellable;
        // an admitted unchanged Rustler body runs to completion and only its
        // completion may be discarded. This metadata check covers both
        // authoring surfaces without maintaining a second MFA inventory here.
        if !matches!(view.cost_metadata.schedule, BifSchedule::Normal) {
            return true;
        }

        // Verified normal-scheduler trapping BIFs registered in the inventory.
        // `dreamvm_internal`'s `connect_node/1` enqueues a `ConnectReq` and
        // traps until the daemon serve loop resolves the dial (`lifecycle.rs`).
        // The `suspend_process` / `resume_process` BIFs trap on a
        // sibling-owning scheduler's ack when the target is owned by another
        // scheduler at N>1 (`process.rs`).
        matches!(
            (view.module, view.function, view.arity),
            ("dreamvm_internal", "connect_node", 1)
                | ("dreamvm_internal", "set_net_ticktime", 2)
                | ("erlang", "suspend_process", 1)
                | ("erlang", "resume_process", 1)
                | ("erts_internal", "suspend_process", 2)
                | ("jiffy", "encode", 1)
                | ("jiffy", "encode", 2)
        )
    }

    /// Classify `bif` for the small-integer arithmetic / comparison fast path
    /// (A2), or `None` if it has no trivial `Int op Int` inline form.
    ///
    /// O(1) indexed read against the table computed at [`BifTable::new`].
    /// `ext`-added BIFs (index >= inventory length) are never arithmetic and
    /// read as `None`. The interpreter's `op_gc_bif1`/`op_gc_bif2` arms call
    /// this, and when it returns `Some` and both operands are small integers,
    /// evaluate inline via [`IntFastOp::eval`] -- skipping the operand slice,
    /// the indirect dispatch call, and the `#[bif]` shim's second clone.
    #[inline]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn int_fast_op(&self, bif: BifRef) -> Option<IntFastOp> {
        self.int_fast_ops
            .get(bif.index() as usize)
            .copied()
            .flatten()
    }

    /// The number of inventory-collected entries (assigned at `new()` time).
    ///
    /// `BifRef` indices 0..inventory_len() are inventory entries.
    /// Indices inventory_len()..total_len() are structured extension entries.
    pub fn inventory_len(&self) -> usize {
        self.entries.len()
    }

    /// Extend the dispatch table with complete BIF registrations.
    ///
    /// Admitted inventory entries keep precedence. Later admitted duplicate
    /// MFAs are skipped in iterator order. Capability-disabled entries reserve
    /// a stable slot but remain absent from lookup, matching
    /// [`Self::with_capabilities`]. Extensions do not join private interpreter
    /// classifications such as the exact selected process-dictionary set.
    ///
    /// # Panics
    ///
    /// Panics if any `entry` is a Rustler dirty-NIF registration
    /// (`is_rustler_dirty_registration`): runtime extension of the Rustler
    /// dirty companion table is unsupported, so the admission companion must
    /// instead be linked from the same generated declaration.
    pub fn extend_entries(&mut self, entries: impl IntoIterator<Item = BifRegistration>) {
        for mut entry in entries {
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            assert!(
                !is_rustler_dirty_registration(&entry),
                "runtime Rustler dirty BIF extensions are unsupported: the admission companion \
                 must be linked from the same generated declaration"
            );
            if mfa_index_get(&self.nif_by_mfa, entry.module, entry.function, entry.arity).is_some()
            {
                continue;
            }
            let idx = self.entries.len() + self.ext.len();
            let admitted = entry.capability.is_none_or(|tag| {
                self.enabled_capabilities
                    .iter()
                    .any(|enabled| enabled == tag)
            });
            if admitted {
                let bif_ref = BifRef::new(idx as u32);
                mfa_index_insert(
                    &mut self.nif_by_mfa,
                    entry.module,
                    entry.function,
                    entry.arity,
                    bif_ref,
                );
                if entry.visibility == BifVisibility::Public {
                    mfa_index_insert(
                        &mut self.by_mfa,
                        entry.module,
                        entry.function,
                        entry.arity,
                        bif_ref,
                    );
                }
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            assert!(
                matches!(entry.cost_metadata.schedule, BifSchedule::Normal),
                "selected stateless registration rejects dirty BIF {}:{}/{}",
                entry.module,
                entry.function,
                entry.arity,
            );
            let (resolved_model, resolved_provenance) =
                resolve_registration_cost(self.cost_overlay, &entry);
            entry.cost_model = resolved_model;
            self.ext.push(entry);
            self.ext_cost_provenance.push(resolved_provenance);
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            if let Some(state) = self.rustler_dirty.as_mut() {
                state.companions.push(None);
            }
        }
    }

    /// Extend the dispatch table with strict duplicate detection.
    ///
    /// Like [`extend_entries`](Self::extend_entries) but panics if any entry's
    /// MFA is already registered. Use this in test code that asserts no two
    /// sources claim the same MFA.
    ///
    /// # Panics
    ///
    /// Panics if any `entry` is a Rustler dirty-NIF registration (same
    /// precondition as [`extend_entries`](Self::extend_entries)), or if any
    /// entry's `(module, function, arity)` is already present in `by_mfa`.
    #[cfg(test)]
    pub fn extend_strict(&mut self, entries: impl IntoIterator<Item = BifRegistration>) {
        for mut entry in entries {
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            assert!(
                !is_rustler_dirty_registration(&entry),
                "runtime Rustler dirty BIF extensions are unsupported: the admission companion \
                 must be linked from the same generated declaration"
            );
            let idx = self.entries.len() + self.ext.len();
            let bif_ref = BifRef::new(idx as u32);
            if mfa_index_get(&self.nif_by_mfa, entry.module, entry.function, entry.arity).is_some()
            {
                panic!(
                    "duplicate BIF registration for {}:{}/{} at ext index {idx}",
                    entry.module, entry.function, entry.arity,
                );
            }
            let admitted = entry.capability.is_none_or(|tag| {
                self.enabled_capabilities
                    .iter()
                    .any(|enabled| enabled == tag)
            });
            if admitted {
                mfa_index_insert(
                    &mut self.nif_by_mfa,
                    entry.module,
                    entry.function,
                    entry.arity,
                    bif_ref,
                );
                if entry.visibility == BifVisibility::Public {
                    mfa_index_insert(
                        &mut self.by_mfa,
                        entry.module,
                        entry.function,
                        entry.arity,
                        bif_ref,
                    );
                }
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            assert!(
                matches!(entry.cost_metadata.schedule, BifSchedule::Normal),
                "selected stateless registration rejects dirty BIF {}:{}/{}",
                entry.module,
                entry.function,
                entry.arity,
            );
            let (resolved_model, resolved_provenance) =
                resolve_registration_cost(self.cost_overlay, &entry);
            entry.cost_model = resolved_model;
            self.ext.push(entry);
            self.ext_cost_provenance.push(resolved_provenance);
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            if let Some(state) = self.rustler_dirty.as_mut() {
                state.companions.push(None);
            }
        }
    }

    /// Return the immutable overlay used to resolve this table.
    ///
    /// The scheduler passes this same value to the process/env table during
    /// construction so all three registration poles share one policy input.
    pub const fn cost_overlay(&self) -> EmbeddedBifCostOverlay {
        self.cost_overlay
    }

    /// Look up a BIF by MFA.
    ///
    /// Returns `Some(BifRef)` if the MFA is registered, `None` otherwise.
    ///
    /// Allocation-free: the nested index is probed straight from the borrowed
    /// name views. Every `call_ext` to ordinary Erlang code reaches this probe
    /// and misses, so the miss must be cheap.
    #[inline]
    pub fn lookup(&self, module: &str, function: &str, arity: u32) -> Option<BifRef> {
        mfa_index_get(&self.by_mfa, module, function, arity)
    }

    /// Resolve a native body for the containing loaded module's NIF stub.
    ///
    /// This method is loader authority, not an alternate runtime dispatch
    /// path. It includes public and `PrivateNif` rows admitted for this VM;
    /// ordinary external and dynamic calls must use [`Self::lookup`].
    #[inline]
    pub fn lookup_nif_intercept(&self, module: &str, function: &str, arity: u32) -> Option<BifRef> {
        mfa_index_get(&self.nif_by_mfa, module, function, arity)
    }

    #[inline]
    fn lookup_process_resolver(&self, module: &str, function: &str, arity: u32) -> Option<BifRef> {
        let key = (module.to_string(), function.to_string(), arity);
        self.process_resolver.get(&key).copied()
    }

    /// Retrieve the `BifEntry` for a resolved [`BifRef`].
    ///
    /// Returns `None` if the index is out of range. Only covers
    /// inventory-collected entries (indices 0..inventory_len). For ext entries
    /// added via [`Self::extend_entries`], use [`Self::entry_view`] which covers
    /// all indices.
    pub fn entry(&self, bif: BifRef) -> Option<&BifEntry> {
        self.entries.get(bif.index() as usize)
    }

    /// Retrieve a [`BifEntryView`] for a resolved [`BifRef`].
    ///
    /// Covers both inventory (0..N) and ext (N..M) indices.
    pub fn entry_view(&self, bif: BifRef) -> Option<BifEntryView<'_>> {
        let idx = bif.index() as usize;
        if idx < self.entries.len() {
            let e = &self.entries[idx];
            Some(BifEntryView {
                module: e.module,
                function: e.function,
                arity: e.arity,
                cost_model: e.cost_model,
                cost_metadata: e.cost_metadata,
                resolved_cost_provenance: self.entry_cost_provenance[idx],
                capability: e.capability,
                visibility: e.visibility,
                native_impl: e.native_impl,
                origin: e.origin,
                func: e.func,
            })
        } else {
            let ext_idx = idx - self.entries.len();
            let e = self.ext.get(ext_idx)?;
            Some(BifEntryView {
                module: e.module,
                function: e.function,
                arity: e.arity,
                cost_model: e.cost_model,
                cost_metadata: e.cost_metadata,
                resolved_cost_provenance: self.ext_cost_provenance[ext_idx],
                capability: e.capability,
                visibility: e.visibility,
                native_impl: e.native_impl,
                origin: e.origin,
                func: e.func,
            })
        }
    }

    /// Return the exact fixed atom whose destination must be prepared before
    /// invoking one nonreplayable selected stateless body.
    ///
    /// Cookie, counters, and atomics mutations use this authority. Their
    /// validation is pure, but an update after staging its fixed result cannot
    /// be replayed if ordinary result construction later requests a retry.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn selected_nonreplayable_fixed_return_atom(&self, bif: BifRef) -> Option<Atom> {
        let entry = self.entry_view(bif)?;
        if entry.module == "erlang"
            && entry.function == "set_cookie"
            && matches!(entry.arity, 1 | 2)
        {
            Some(Atom::known("true"))
        } else if (entry.module == "counters"
            && entry.arity == 3
            && matches!(entry.function, "add" | "sub" | "put"))
            || (entry.module == "prim_buffer" && entry.function == "unlock" && entry.arity == 1)
            || (entry.module == "atomics"
                && matches!(
                    (entry.function, entry.arity),
                    ("add" | "put", 3) | ("compare_exchange", 4)
                ))
        {
            Some(Atom::known("ok"))
        } else {
            None
        }
    }

    /// Whether one resource callback result must survive destination retry.
    ///
    /// Every selected cookie, counters, and atomics row charges and executes once.
    /// A term-building row retains a rootless build plan, invalid arguments
    /// retain a value-free exception, and fixed-atom mutations use the
    /// separately prepared word.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn selected_once_only_resource_bif(&self, bif: BifRef) -> bool {
        self.entry_view(bif).is_some_and(|entry| {
            (entry.module == "erlang"
                && entry.function == "set_cookie"
                && matches!(entry.arity, 1 | 2))
                || (entry.module == "counters"
                    && matches!(
                        (entry.function, entry.arity),
                        ("new" | "get", 2) | ("add" | "sub" | "put", 3) | ("info", 1)
                    ))
                || (entry.module == "prim_buffer" && entry.function == "skip" && entry.arity == 2)
                || (entry.module == "prim_buffer" && entry.function == "unlock" && entry.arity == 1)
                || (entry.module == "erts_internal"
                    && entry.function == "atomics_new"
                    && entry.arity == 2)
                || (entry.module == "atomics"
                    && matches!(
                        (entry.function, entry.arity),
                        ("get", 2)
                            | ("put" | "add" | "add_get" | "exchange", 3)
                            | ("compare_exchange", 4)
                            | ("info", 1)
                    ))
        })
    }

    /// Return the process-table slot encoded by a resolver sentinel.
    ///
    /// Process-aware MFAs use [`BifRef`] only as a lowering-time carrier; the
    /// offset is not a stateless dispatch-table index. Execution engines use
    /// this inverse when an instruction stores the generic handle shape but
    /// still needs to route the call through `ProcessBifTable`.
    ///
    /// Returns `None` for stateless handles and for values outside the
    /// resolver's canonical process-symbol range.
    #[doc(hidden)]
    pub fn process_bif_index(&self, bif: BifRef) -> Option<usize> {
        let offset = bif.index().checked_sub(PROCESS_BIF_SENTINEL_BASE)? as usize;
        self.process_symbols.get(offset)?;
        Some(offset)
    }

    /// Dispatch a BIF call by [`BifRef`].
    ///
    /// Retrieves the entry and invokes the BIF body shim with `args`. The
    /// shim call is wrapped in [`std::panic::catch_unwind`]: a panic inside a
    /// BIF body is converted to a catchable `error:rust_panic` exception
    /// rather than unwinding through the scheduler thread and crashing the
    /// whole VM (every BEAM process dies with it). This matches the sibling
    /// process-context dispatch path (the same `rust_panic` reason atom) and
    /// the OTP NIF-panic-isolation discipline
    /// in `docs/stewardship/resilience.md`: a crashing process is normal BEAM
    /// behaviour, a crashing VM is a bug. Reachable via any dispatch path that
    /// can route a user `.beam` call into a panicking body -- e.g. a pdict
    /// MFA that a dynamic-apply site misroutes into the table (the live
    /// `put(foo, bar).` REPL crash) or any future registration stub that
    /// panics. See the backlog "registry shim has no catch_unwind" entry.
    ///
    /// This is the body-level table operation; it has no scheduled process to
    /// charge. Execution engines must evaluate
    /// [`reduction_cost`](Self::reduction_cost), apply their scheduling-policy
    /// multiplier, dispatch the body, and drain any
    /// [`dreamvm_error::extra_reductions`] as one accounted operation. DREAM's
    /// interpreter and JIT centralize that sequence rather than repeating it in
    /// individual opcode or intercept arms.
    ///
    /// Panics if the [`BifRef`] is out of range (a programming error;
    /// the interpreter should only dispatch valid refs).
    ///
    /// Panics with a descriptive diagnostic if `bif` is a process-BIF
    /// sentinel (index at or above the private process-BIF sentinel base): those BIFs require
    /// `ProcessTable` access and must be dispatched via the
    /// `ProcessBifCtx` path, not the `BifFn` path.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn dispatch(&self, bif: BifRef, args: &[Term]) -> dreamvm_error::NativeOutcome {
        self.dispatch_with_caller(bif, args, None)
    }

    /// Dispatch from one scheduled BEAM process.
    ///
    /// The caller is consumed only by a marked Rustler dirty companion. Other
    /// stateless BIFs retain the same dispatch path and do not clone it.
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn dispatch_for_process(
        &self,
        bif: BifRef,
        args: &[Term],
        caller: &Pid,
    ) -> dreamvm_error::NativeOutcome {
        self.dispatch_with_caller(bif, args, Some(caller))
    }

    /// Dispatch one marked dirty Rustler NIF with exact loaded-resource
    /// authority resolved by the interpreter.
    ///
    /// This is deliberately separate from [`Self::dispatch_for_process`]:
    /// ordinary BIF traffic keeps its existing path, while the owned
    /// capability crosses only the dirty worker boundary that needs it.
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn dispatch_for_process_with_loaded_resource(
        &self,
        bif: BifRef,
        args: &[Term],
        caller: &Pid,
        loaded_resource_call: dreamvm_resources::LoadedResourceCallCapability,
    ) -> dreamvm_error::NativeOutcome {
        let idx = bif.index() as usize;
        let entry = self.entry_view(bif).unwrap_or_else(|| {
            panic!(
                "BifRef({}) has no dispatchable entry for dirty Rustler resource dispatch",
                bif.index()
            )
        });
        let (companion, vm) = self
            .rustler_dirty
            .as_ref()
            .and_then(|state| {
                state
                    .companions
                    .get(idx)
                    .and_then(|companion| *companion)
                    .map(|companion| (companion, state.vm.as_ref()))
            })
            .unwrap_or_else(|| {
                panic!(
                    "{}:{}/{} received loaded-resource authority without a marked Rustler dirty companion",
                    entry.module, entry.function, entry.arity
                )
            });
        let Some(vm) = vm else {
            tracing::error!(
                module = entry.module,
                function = entry.function,
                arity = entry.arity,
                "marked Rustler dirty BIF has no exact VM binding"
            );
            return dreamvm_error::NativeOutcome::Except(rust_panic_exception());
        };
        Self::dispatch_rustler_dirty_isolated(
            companion,
            vm,
            Some(caller),
            Some(loaded_resource_call),
            args,
        )
    }

    /// Whether `bif` has a same-declaration Rustler dirty companion.
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn is_rustler_dirty(&self, bif: BifRef) -> bool {
        let idx = bif.index() as usize;
        self.rustler_dirty.as_ref().is_some_and(|state| {
            state
                .companions
                .get(idx)
                .is_some_and(|companion| companion.is_some())
        })
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn dispatch_with_caller(
        &self,
        bif: BifRef,
        args: &[Term],
        caller: Option<&Pid>,
    ) -> dreamvm_error::NativeOutcome {
        let idx = bif.index() as usize;
        if bif.index() >= PROCESS_BIF_SENTINEL_BASE {
            panic!(
                "BifRef({}) is a process-BIF sentinel -- a process-context BIF was dispatched \
                 through the BifFn path, which has no ProcessTable access. Fixed-opcode process \
                 BIFs must be admitted explicitly by the interpreter; all others arrive through \
                 call_ext and ProcessBifCtx. This is an IR-lowering or runtime-routing bug.",
                bif.index()
            );
        }
        let entry = if idx < self.entries.len() {
            &self.entries[idx]
        } else {
            let ext_idx = idx - self.entries.len();
            self.ext.get(ext_idx).unwrap_or_else(|| {
                panic!(
                    "BifRef({}) out of range (inventory len {}, ext len {})",
                    bif.index(),
                    self.entries.len(),
                    self.ext.len()
                )
            })
        };
        if let Some((companion, vm)) = self.rustler_dirty.as_ref().and_then(|state| {
            state
                .companions
                .get(idx)
                .and_then(|companion| *companion)
                .map(|companion| (companion, state.vm.as_ref()))
        }) {
            let Some(vm) = vm else {
                tracing::error!(
                    module = entry.module,
                    function = entry.function,
                    arity = entry.arity,
                    "marked Rustler dirty BIF has no exact VM binding"
                );
                return dreamvm_error::NativeOutcome::Except(rust_panic_exception());
            };
            return Self::dispatch_rustler_dirty_isolated(companion, vm, caller, None, args);
        }
        let func = entry.func;
        Self::dispatch_isolated(func, args)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn dispatch_rustler_dirty_isolated(
        func: RustlerDirtyBifFn,
        vm: &std::sync::Arc<DirtyRustlerVm>,
        caller: Option<&Pid>,
        loaded_resource_call: Option<dreamvm_resources::LoadedResourceCallCapability>,
        args: &[Term],
    ) -> dreamvm_error::NativeOutcome {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            func(
                RustlerDirtyDispatch::new(vm, caller, loaded_resource_call),
                args,
            )
        })) {
            Ok(outcome) => outcome,
            Err(payload) => {
                tracing::error!(
                    panic = panic_payload_message(&*payload),
                    "dirty Rustler NIF body panicked during dispatch; isolated to \
                     error:rust_panic so the dirty scheduler thread and VM survive (the \
                     offending process raises instead)."
                );
                dreamvm_error::NativeOutcome::Except(rust_panic_exception())
            }
        }
    }

    /// Evaluate the registered reduction cost against the live arguments.
    ///
    /// Dynamic registrations run their generated callback; flat registrations
    /// return the stored constant.
    ///
    /// # Panics
    ///
    /// Panics when `bif` is not a dispatchable table entry, matching
    /// [`dispatch`](Self::dispatch): a resolved runtime BIF must never
    /// silently become free because its handle is invalid.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn reduction_cost(&self, bif: BifRef, args: &[Term]) -> u32 {
        let entry = self.entry_view(bif).unwrap_or_else(|| {
            panic!(
                "BifRef({}) has no dispatchable entry for reduction accounting",
                bif.index()
            )
        });
        entry.cost_model.evaluate(args)
    }

    /// Invoke a BIF body `func`, isolating a panic into a typed exception.
    ///
    /// `func` is a `fn(&[Term]) -> NativeOutcome` pointer and `args` is a shared
    /// slice, so the closure is `UnwindSafe` by construction (no interior
    /// mutability crosses the boundary). On a caught panic this yields
    /// `NativeOutcome::Except(error:rust_panic)` -- the same reason atom and
    /// class the process-context dispatch path produces -- so the interpreter's
    /// `Except` dispatch arm routes it through normal catch/try/exit handling.
    /// The process dies (or the user's `catch` handles it); the VM survives.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn dispatch_isolated(func: BifFn, args: &[Term]) -> dreamvm_error::NativeOutcome {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| func(args))) {
            Ok(outcome) => outcome,
            Err(payload) => {
                tracing::error!(
                    panic = panic_payload_message(&*payload),
                    "BIF body panicked during dispatch; isolated to error:rust_panic so the \
                     scheduler thread and VM survive (the offending process raises instead). \
                     A panicking BIF body is a DREAM bug -- a release build masks it as a typed \
                     error, a debug build surfaces the original panic in tests."
                );
                dreamvm_error::NativeOutcome::Except(rust_panic_exception())
            }
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn selected_entry(&self, bif: BifRef) -> Result<&BifRegistration, StatelessDispatchFault> {
        let index = bif.index();
        if index >= PROCESS_BIF_SENTINEL_BASE {
            return Err(StatelessDispatchFault::ProcessBifSentinel { index });
        }
        let index = index as usize;
        if index < self.entries.len() {
            return Ok(&self.entries[index]);
        }
        self.ext
            .get(index - self.entries.len())
            .ok_or(StatelessDispatchFault::MissingEntry {
                index: bif.index(),
                inventory_len: self.entries.len(),
                extension_len: self.ext.len(),
            })
    }

    /// Evaluate one selected stateless reduction cost against the exact
    /// lexical operand cohort used by dispatch.
    ///
    /// # Errors
    ///
    /// Returns a typed boundary fault for a process sentinel, an invalid
    /// handle, or a panicking dynamic-cost callback.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn reduction_cost(
        &self,
        bif: BifRef,
        args: BifArgs<'_>,
    ) -> Result<u32, StatelessDispatchFault> {
        let entry = self.selected_entry(bif)?;
        #[cfg(feature = "test-observability")]
        crate::counters::record_selected_counters_cost(entry.module, entry.function, entry.arity);
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            entry.cost_model.evaluate(args)
        }))
        .map_err(|_| StatelessDispatchFault::CostCallbackPanicked { index: bif.index() })
    }

    /// Dispatch one selected stateless BIF over its owner-borrowed operands.
    ///
    /// A body panic is installed as the resident `error:rust_panic` exception
    /// when no terminal has been staged. Contract failures that cannot safely
    /// overwrite or fabricate a terminal remain typed dispatch faults.
    ///
    /// # Errors
    ///
    /// Returns [`StatelessDispatchFault`] for invalid routing, callback/outcome
    /// contract violations, or failed panic-exception installation.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn dispatch<'call>(
        &self,
        bif: BifRef,
        call: &mut NativeCall<'call>,
        args: BifArgs<'call>,
    ) -> Result<NativeOutcome<'call>, StatelessDispatchFault> {
        let entry = self.selected_entry(bif)?;
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (entry.func)(call, args))) {
            Ok(outcome) => {
                let (name, synchronous) = match &outcome {
                    NativeOutcome::NotHandled => ("NotHandled", false),
                    NativeOutcome::Return(_) => ("Return", true),
                    NativeOutcome::Except(_) => ("Except", true),
                    NativeOutcome::TrapFuture(_) => ("TrapFuture", false),
                    NativeOutcome::YieldingBifStart(_) => ("YieldingBifStart", false),
                    NativeOutcome::MailboxAwaitStart(_) => ("MailboxAwaitStart", false),
                    NativeOutcome::ExitBuild(_) => ("ExitBuild", false),
                };
                let terminal_installed = call.terminal_installed();
                if synchronous != terminal_installed {
                    return Err(StatelessDispatchFault::OutcomeContract {
                        index: bif.index(),
                        outcome: name,
                        terminal_installed,
                    });
                }
                Ok(outcome)
            }
            Err(payload) => {
                tracing::error!(
                    panic = panic_payload_message(&*payload),
                    "selected stateless BIF body panicked during dispatch; isolating the \
                     fault to the resident rust_panic exception"
                );
                if call.terminal_installed() {
                    return Err(StatelessDispatchFault::PanicAfterTerminal { index: bif.index() });
                }
                call.raise(ExceptionSpec::RustPanic).map_err(|rejection| {
                    StatelessDispatchFault::PanicExceptionInstall {
                        index: bif.index(),
                        rejection,
                    }
                })
            }
        }
    }

    /// Return the total number of registered BIFs (inventory + ext).
    pub fn total_len(&self) -> usize {
        self.entries.len() + self.ext.len()
    }

    /// Fingerprint the exact dense BIF inventory represented by this table.
    ///
    /// The table is the canonical producer because it owns the final MFA
    /// lookup, loader-only NIF admission, stable indices, capabilities,
    /// implementation provenance, trap contract, and wrapper requirements
    /// consumed by native lowering.
    ///
    /// # Errors
    ///
    /// Returns the first missing dense table row.
    pub fn abi_fingerprint(&self) -> Result<BifAbiFingerprint, BifAbiFingerprintError> {
        let mut hasher = Sha256::new();
        hasher.update(b"DREAM_STATIC_BIF_ABI_V2");
        hasher.update((self.total_len() as u64).to_le_bytes());
        for index in 0..self.total_len() {
            let bif = BifRef::new(index as u32);
            let entry = self
                .entry_view(bif)
                .ok_or(BifAbiFingerprintError::MissingDenseEntry { index })?;
            hasher.update((index as u64).to_le_bytes());
            hash_bif_abi_string(&mut hasher, entry.module);
            hash_bif_abi_string(&mut hasher, entry.function);
            hasher.update(entry.arity.to_le_bytes());
            hash_bif_abi_optional_string(&mut hasher, entry.capability);
            hasher.update([match entry.visibility {
                BifVisibility::Public => 0,
                BifVisibility::PrivateNif => 1,
            }]);
            hash_bif_abi_string(&mut hasher, entry.native_impl);
            hash_bif_abi_string(&mut hasher, entry.origin);
            hasher.update([u8::from(
                self.lookup(entry.module, entry.function, entry.arity) == Some(bif),
            )]);
            hasher.update([u8::from(
                self.lookup_nif_intercept(entry.module, entry.function, entry.arity) == Some(bif),
            )]);
            hasher.update([u8::from(self.bif_may_trap(bif))]);
            hasher.update([u8::from(self.requires_wrapper(bif))]);
        }
        Ok(BifAbiFingerprint(hasher.finalize().into()))
    }

    /// Populate the resolver-only index for process-context BIFs.
    ///
    /// After this call, [`BifTable::resolve_bif`] returns `Some(BifRef)` for
    /// every process MFA admitted by the active provider. Default builds walk
    /// `PROCESS_BIF_REGISTRY` followed by `ENV_BIF_REGISTRY`. Selected builds
    /// walk only `SELECTED_PROCESS_BIF_REGISTRY`. The returned
    /// [`BifRef`] values use indices at or above the private process-BIF
    /// sentinel base, outside the normal dispatch range.
    ///
    /// **This does NOT touch the static BIF dispatch path.**
    /// [`BifTable::lookup`] is unchanged; the interpreter's `static_bif_ref`
    /// lookup still returns `None` for process BIFs. Direct call sites may
    /// separately cache the `ProcessBifTable` slot via
    /// [`BifResolver::resolve_process_bif_index`], but dispatch still goes
    /// through `ProcessBifCtx`.
    ///
    /// **Why resolver stubs, not real entries.** Process BIFs require process
    /// context that the static `BifFn` signature cannot carry. Most arrive via
    /// `call_ext` and are intercepted by `ProcessBifCtx`; the interpreter also
    /// admits the exact fixed-opcode process BIFs emitted by the pinned OTP
    /// operation table. Any other sentinel that reaches [`BifTable::dispatch`]
    /// still panics rather than silently entering the wrong authority.
    ///
    /// Each provider is hinted in the same order its `ProcessBifTable` build
    /// assigns slots. The sentinel's offset is the slot index, so the walks
    /// must not diverge.
    ///
    /// # Panics
    ///
    /// Panics (always-on `assert!`, not debug-only) if called more than once
    /// on the same table (`self.process_symbols` already non-empty), or if the
    /// active provider registers the same `(module, function, arity)` twice.
    pub fn extend_process_bif_resolver(&mut self) {
        assert!(
            self.process_symbols.is_empty(),
            "process BIF resolver may be extended only once"
        );
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let registrations = crate::process::PROCESS_BIF_REGISTRY
            .iter()
            .map(|e| (e.module, e.function, e.arity))
            .chain(
                crate::process::ENV_BIF_REGISTRY
                    .iter()
                    .map(|e| (e.module, e.function, e.arity)),
            );
        #[cfg(feature = "term-heap-kernel-migration")]
        let registrations = crate::process::SELECTED_PROCESS_BIF_REGISTRY
            .iter()
            .map(|e| (e.module, e.function, e.arity));
        for (offset, (module, function, arity)) in registrations.enumerate() {
            let key = (module.to_string(), function.to_string(), arity);
            let sentinel = BifRef::new(PROCESS_BIF_SENTINEL_BASE + offset as u32);
            assert!(
                !self.process_resolver.contains_key(&key),
                "duplicate process BIF resolver entry for {module}:{function}/{arity}",
            );
            self.process_resolver.insert(key, sentinel);
            self.process_symbols
                .push((module.to_string(), function.to_string(), arity));
        }
    }
}

fn hash_bif_abi_string(hasher: &mut Sha256, value: &str) {
    hasher.update((value.len() as u64).to_le_bytes());
    hasher.update(value.as_bytes());
}

fn hash_bif_abi_optional_string(hasher: &mut Sha256, value: Option<&str>) {
    match value {
        Some(value) => {
            hasher.update([1]);
            hash_bif_abi_string(hasher, value);
        }
        None => hasher.update([0]),
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn is_rustler_dirty_registration(entry: &BifRegistration) -> bool {
    entry.cost_metadata.authoring_surface == NativeAuthoringSurface::Rustler
        && matches!(
            entry.cost_metadata.schedule,
            BifSchedule::DirtyCpu | BifSchedule::DirtyIo
        )
}

// ---------------------------------------------------------------------------
// BifEntryView
// ---------------------------------------------------------------------------

/// A borrowed view of a BIF entry, covering both static and ext entries.
///
/// Returned by [`BifTable::entry_view`]; avoids the `'static` limitation of
/// [`BifTable::entry`] for dynamically added ext entries.
#[derive(Debug, Clone, Copy)]
pub struct BifEntryView<'a> {
    /// The Erlang module.
    pub module: &'a str,
    /// The function name.
    pub function: &'a str,
    /// The function arity.
    pub arity: u32,
    /// Executable reduction-cost model.
    pub cost_model: BifCostModel,
    /// Cold authoring metadata for cost audit and calibration tooling.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub cost_metadata: dreamvm_bif_traits::BifCostMetadata,
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub cost_metadata: dreamvm_error::BifCostMetadata,
    /// Why this executable model won during table construction.
    pub resolved_cost_provenance: ResolvedBifCostProvenance,
    /// Optional construction-time capability gate.
    pub capability: Option<&'a str>,
    /// BEAM-side lookup visibility of this dense dispatch row.
    pub visibility: BifVisibility,
    /// Cargo package that emitted or owns the registration.
    pub native_impl: &'a str,
    /// Rust declaration or manual-registry provenance.
    pub origin: &'a str,
    /// The BIF body function pointer.
    pub func: BifFn,
}

impl Default for BifTable {
    fn default() -> Self {
        Self::new()
    }
}

impl BifResolver for BifTable {
    /// Resolve an MFA to a [`BifRef`] at IR-lowering time.
    ///
    /// Checks the runtime dispatch table first (`by_mfa`: static +
    /// ext BIFs). If not found there, checks the resolver-only index
    /// populated by [`BifTable::extend_process_bif_resolver`] for
    /// process-context BIFs.
    ///
    /// The sentinel [`BifRef`] values returned for process BIFs are
    /// valid at lowering time; if ever dispatched at runtime via the
    /// `BifFn` path, [`BifTable::dispatch`] panics with a diagnostic.
    fn resolve_bif(&self, module: &Atom, function: &Atom, arity: u32) -> Option<BifRef> {
        self.lookup(module.as_str(), function.as_str(), arity)
            .or_else(|| self.lookup_process_resolver(module.as_str(), function.as_str(), arity))
    }

    /// Static-table-only resolution for the IR external-function BIF cache.
    ///
    /// Consults [`BifTable::lookup`] (the `by_mfa` static + ext index) and
    /// intentionally NOT the process-resolver: process BIFs dispatch through
    /// the process-BIF table at runtime, so a sentinel cached on `ExtFunc`
    /// would be mis-dispatched through the static `BifFn` path. Returning
    /// `None` for a process BIF leaves the dispatch chain's process-BIF lookup
    /// to resolve it, identical to the pre-cache behaviour.
    fn resolve_static_bif(&self, module: &Atom, function: &Atom, arity: u32) -> Option<BifRef> {
        self.lookup(module.as_str(), function.as_str(), arity)
    }

    fn resolve_nif_intercept(&self, module: &Atom, function: &Atom, arity: u32) -> Option<BifRef> {
        self.lookup_nif_intercept(module.as_str(), function.as_str(), arity)
            .or_else(|| self.lookup_process_resolver(module.as_str(), function.as_str(), arity))
    }

    /// Process-BIF-table-only resolution for direct `call_ext` hints.
    ///
    /// [`BifTable::extend_process_bif_resolver`] stores sentinel [`BifRef`]
    /// values whose offset from the private process-BIF sentinel base is the
    /// matching active-provider registry index. `ProcessBifTable::new` builds
    /// from the same provider-specific registry order, so the offset is also
    /// the dispatch slot index.
    fn resolve_process_bif_index(&self, module: &Atom, function: &Atom, arity: u32) -> Option<u32> {
        let bif = self.lookup_process_resolver(module.as_str(), function.as_str(), arity)?;
        debug_assert!(bif.index() >= PROCESS_BIF_SENTINEL_BASE);
        Some(bif.index() - PROCESS_BIF_SENTINEL_BASE)
    }
}

impl BifSymbolizer for BifTable {
    fn symbolize_bif(&self, bif: BifRef) -> Option<erly_symbols::Mfa> {
        if let Some(entry) = self.entry_view(bif) {
            return Some(erly_symbols::Mfa::new(
                Atom::from_utf8(entry.module.as_bytes()).ok()?,
                Atom::from_utf8(entry.function.as_bytes()).ok()?,
                entry.arity,
            ));
        }

        let offset = bif.index().checked_sub(PROCESS_BIF_SENTINEL_BASE)?;
        let (module, function, arity) = self.process_symbols.get(offset as usize)?;
        Some(erly_symbols::Mfa::new(
            Atom::from_utf8(module.as_bytes()).ok()?,
            Atom::from_utf8(function.as_bytes()).ok()?,
            *arity,
        ))
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use dreamvm_term::Term;

    use super::*;

    // -----------------------------------------------------------------------
    // BifTable: static registry
    // -----------------------------------------------------------------------

    #[test]
    fn new_table_resolves_erlang_plus_2() {
        let table = BifTable::new();
        assert!(
            table.lookup("erlang", "+", 2).is_some(),
            "erlang:+/2 must resolve in a fresh BifTable"
        );
    }

    #[test]
    fn inventory_indices_follow_canonical_descriptor_order() {
        let table = BifTable::new();
        let descriptors: Vec<_> = (0..table.inventory_len())
            .map(|index| {
                let entry = table
                    .entry_view(BifRef::new(index as u32))
                    .expect("inventory index is dense");
                (
                    entry.module,
                    entry.function,
                    entry.arity,
                    entry.capability,
                    entry.native_impl,
                    entry.origin,
                )
            })
            .collect();

        assert!(
            descriptors.windows(2).all(|pair| pair[0] <= pair[1]),
            "BifRef assignment must not depend on linker inventory order"
        );
    }

    #[test]
    fn abi_fingerprint_is_stable_and_tracks_actual_capability_admission() {
        let bare = BifTable::new();
        let same = BifTable::new();
        let capable = BifTable::with_capabilities(&["clock"]);

        assert_eq!(
            bare.abi_fingerprint().expect("dense table"),
            same.abi_fingerprint().expect("dense table")
        );
        assert_ne!(
            bare.abi_fingerprint().expect("dense table"),
            capable.abi_fingerprint().expect("dense table"),
            "lookup admission is part of the callable ABI"
        );
    }

    #[test]
    fn abi_fingerprint_tracks_capability_gated_private_nif_admission() {
        let registration = BifRegistration {
            module: "private_capability_test",
            function: "hidden",
            arity: 1,
            cost_model: dreamvm_error::BifCostModel::Constant(1),
            func: dummy_bif,
            cost_metadata: dreamvm_error::BifCostMetadata::legacy(),
            capability: Some("private-capability-test"),
            visibility: BifVisibility::PrivateNif,
            native_impl: env!("CARGO_PKG_NAME"),
            origin: module_path!(),
        };
        let mut disabled = BifTable::new();
        disabled.extend_entries([registration]);
        let mut enabled = BifTable::with_capabilities(&["private-capability-test"]);
        enabled.extend_entries([registration]);

        assert_eq!(
            disabled.lookup("private_capability_test", "hidden", 1),
            None
        );
        assert_eq!(enabled.lookup("private_capability_test", "hidden", 1), None);
        assert_eq!(
            disabled.lookup_nif_intercept("private_capability_test", "hidden", 1),
            None
        );
        assert!(
            enabled
                .lookup_nif_intercept("private_capability_test", "hidden", 1)
                .is_some()
        );
        assert_ne!(
            disabled.abi_fingerprint().expect("dense table"),
            enabled.abi_fingerprint().expect("dense table"),
            "loader-only capability admission is part of the BIF ABI"
        );
    }

    #[test]
    fn new_table_does_not_resolve_unknown_mfa() {
        // An MFA not registered by any #[bif] in the linked test binary.
        let table = BifTable::new();
        assert!(
            table.lookup("erlang", "not_a_real_bif", 0).is_none(),
            "unregistered MFA must NOT resolve in a fresh BifTable"
        );
    }

    #[test]
    fn entry_for_out_of_range_bif_ref_returns_none() {
        let table = BifTable::new();
        // Use an index well past the end of the inventory-collected entries.
        let out_of_range = BifRef::new(table.inventory_len() as u32 + 100);
        assert!(
            table.entry(out_of_range).is_none(),
            "entry() must return None for out-of-range BifRef"
        );
    }

    #[test]
    fn entry_view_for_out_of_range_returns_none() {
        let table = BifTable::new();
        let out_of_range = BifRef::new(9999);
        assert!(
            table.entry_view(out_of_range).is_none(),
            "entry_view() must return None for out-of-range BifRef"
        );
    }

    #[test]
    fn static_bif_symbolization_is_the_canonical_inverse() {
        let table = BifTable::new();
        let plus = table.lookup("erlang", "+", 2).expect("registered BIF");
        let mfa = table.symbolize_bif(plus).expect("symbolizable BIF");

        assert_eq!(mfa.module.as_str(), "erlang");
        assert_eq!(mfa.function.as_str(), "+");
        assert_eq!(mfa.arity, 2);
        assert_eq!(
            table.resolve_bif(&mfa.module, &mfa.function, mfa.arity),
            Some(plus)
        );
    }

    #[test]
    fn process_bif_symbolization_uses_registry_order_and_is_unique() {
        let mut table = BifTable::new();
        table.extend_process_bif_resolver();
        let mut seen = HashSet::default();

        for (offset, (module, function, arity)) in table.process_symbols.iter().enumerate() {
            let handle = BifRef::new(PROCESS_BIF_SENTINEL_BASE + offset as u32);
            let mfa = table.symbolize_bif(handle).expect("process BIF symbol");
            assert_eq!(mfa.module.as_str(), module);
            assert_eq!(mfa.function.as_str(), function);
            assert_eq!(mfa.arity, *arity);
            assert_eq!(
                table.resolve_bif(&mfa.module, &mfa.function, mfa.arity),
                Some(handle),
                "process registry order and inverse symbol table diverged",
            );
            assert!(
                seen.insert((module.clone(), function.clone(), *arity)),
                "duplicate canonical process BIF identity",
            );
        }

        let past_end = BifRef::new(PROCESS_BIF_SENTINEL_BASE + table.process_symbols.len() as u32);
        assert!(table.symbolize_bif(past_end).is_none());
    }

    #[test]
    fn process_bif_sentinel_decodes_only_canonical_process_slots() {
        let mut table = BifTable::new();
        table.extend_process_bif_resolver();

        let static_bif = table.lookup("erlang", "+", 2).expect("registered BIF");
        assert_eq!(table.process_bif_index(static_bif), None);

        for offset in 0..table.process_symbols.len() {
            let sentinel = BifRef::new(PROCESS_BIF_SENTINEL_BASE + offset as u32);
            assert_eq!(table.process_bif_index(sentinel), Some(offset));
        }

        let past_end = BifRef::new(PROCESS_BIF_SENTINEL_BASE + table.process_symbols.len() as u32);
        assert_eq!(table.process_bif_index(past_end), None);
    }

    #[test]
    fn local_nif_resolution_retains_process_bif_sentinels() {
        let mut table = BifTable::new();
        table.extend_process_bif_resolver();
        let (module, function, arity) = table
            .process_symbols
            .iter()
            .find(|(module, function, arity)| {
                table
                    .lookup_nif_intercept(module, function, *arity)
                    .is_none()
            })
            .expect("process registry must contain a process-only MFA");
        let module_atom = atom(module);
        let function_atom = atom(function);
        let sentinel = table
            .resolve_bif(&module_atom, &function_atom, *arity)
            .expect("process resolver sentinel");

        assert_eq!(table.lookup(module, function, *arity), None);
        assert_eq!(
            table.resolve_static_bif(&module_atom, &function_atom, *arity),
            None
        );
        assert_eq!(
            table.resolve_nif_intercept(&module_atom, &function_atom, *arity),
            Some(sentinel),
            "local NIF binding must retain the pre-existing process resolver arm",
        );
        assert!(table.process_bif_index(sentinel).is_some());
    }

    // -----------------------------------------------------------------------
    // Structured extensions are reachable via lookup + entry_view
    // -----------------------------------------------------------------------

    fn dummy_bif(args: &[Term]) -> dreamvm_error::NativeOutcome {
        dreamvm_error::NativeOutcome::Return(args.first().cloned().unwrap_or(Term::from(0i64)))
    }

    fn test_registration(
        module: &'static str,
        function: &'static str,
        arity: u32,
        cost: u32,
        func: BifFn,
    ) -> BifRegistration {
        BifRegistration::manual(
            module,
            function,
            arity,
            cost,
            func,
            dreamvm_error::BifCostMetadata::legacy(),
            env!("CARGO_PKG_NAME"),
            module_path!(),
        )
    }

    #[test]
    fn structured_extension_registers_entry_and_lookup_resolves_it() {
        // Adding a single fake BIF should make it findable by MFA.
        let mut table = BifTable::new();
        table.extend_entries([test_registration(
            "lists",
            "reverse",
            1u32,
            5u32,
            dummy_bif as BifFn,
        )]);
        let bif_ref = table.lookup("lists", "reverse", 1);
        assert!(
            bif_ref.is_some(),
            "lists:reverse/1 must resolve after structured extension"
        );
    }

    #[test]
    fn private_nif_extension_resolves_only_for_local_stub_binding() {
        use dreamvm_term::BifResolver;

        let mut table = BifTable::new();
        let private = BifRef::new(table.total_len() as u32);
        table.extend_entries([
            test_registration("private_nif_test", "hidden", 1, 1, dummy_bif).private_nif(),
        ]);
        let module = atom("private_nif_test");
        let function = atom("hidden");

        assert_eq!(table.lookup("private_nif_test", "hidden", 1), None);
        assert_eq!(table.resolve_bif(&module, &function, 1), None);
        assert_eq!(table.resolve_static_bif(&module, &function, 1), None);
        assert_eq!(
            table.resolve_nif_intercept(&module, &function, 1),
            Some(private)
        );
        assert_eq!(
            table
                .entry_view(private)
                .expect("private dense row")
                .visibility,
            BifVisibility::PrivateNif
        );
        assert_eq!(
            table
                .dispatch(private, &[Term::from(42i64)])
                .into_sync_result()
                .expect("private row remains dispatchable by its bound handle"),
            Term::from(42i64)
        );
    }

    #[test]
    fn structured_extension_resolves_embedded_overlay_once_when_appended() {
        static ROWS: [dreamvm_error::EmbeddedBifCost; 1] = [dreamvm_error::EmbeddedBifCost {
            pole: dreamvm_error::BifCostPole::Stateless,
            module: "overlay_test",
            function: "run",
            arity: 1,
            native_impl: "overlay-native",
            origin: "overlay::run",
            cost: 37,
        }];
        let mut table = BifTable::with_capabilities_and_cost_overlay(
            &[],
            dreamvm_error::EmbeddedBifCostOverlay::new(&ROWS),
        );
        table.extend_entries([BifRegistration {
            module: "overlay_test",
            function: "run",
            arity: 1,
            cost_model: dreamvm_error::BifCostModel::Constant(1),
            func: dummy_bif,
            cost_metadata: dreamvm_error::BifCostMetadata::declared(
                dreamvm_error::DeclaredBifCostProvenance::Default,
                dreamvm_error::ReductionChargeOwner::DispatchDescriptor,
                dreamvm_error::BifSchedule::Normal,
                dreamvm_error::NativeAuthoringSurface::DreamBif,
                dreamvm_error::DeclaredBifCostKind::Default,
                None,
            ),
            capability: None,
            visibility: BifVisibility::Public,
            native_impl: "overlay-native",
            origin: "overlay::run",
        }]);

        let bif = table.lookup("overlay_test", "run", 1).expect("extension");
        let view = table.entry_view(bif).expect("inspection view");
        assert_eq!(table.reduction_cost(bif, &[]), 37);
        assert_eq!(view.cost_model.constant(), Some(37));
        assert_eq!(
            view.resolved_cost_provenance,
            dreamvm_error::ResolvedBifCostProvenance::EmbeddedOverlay
        );
    }

    #[test]
    fn structured_extension_index_is_past_inventory_entries() {
        // Ext BifRef indices must not overlap with inventory-collected indices.
        let mut table = BifTable::new();
        let inventory_len = table.inventory_len();
        table.extend_entries([test_registration(
            "lists",
            "reverse",
            1u32,
            5u32,
            dummy_bif as BifFn,
        )]);
        let bif_ref = table
            .lookup("lists", "reverse", 1)
            .expect("must resolve after structured extension");
        assert!(
            bif_ref.index() as usize >= inventory_len,
            "ext BifRef index {} must be >= inventory_len {}",
            bif_ref.index(),
            inventory_len,
        );
    }

    #[test]
    fn entry_view_returns_correct_mfa_for_ext_entry() {
        let mut table = BifTable::new();
        table.extend_entries([test_registration(
            "maps",
            "get",
            2u32,
            3u32,
            dummy_bif as BifFn,
        )]);
        let bif_ref = table
            .lookup("maps", "get", 2)
            .expect("maps:get/2 must resolve");
        let view = table
            .entry_view(bif_ref)
            .expect("entry_view must return Some");
        assert_eq!(view.module, "maps");
        assert_eq!(view.function, "get");
        assert_eq!(view.arity, 2);
        assert_eq!(view.cost_model.constant(), Some(3));
        assert_eq!(
            view.cost_metadata,
            dreamvm_error::BifCostMetadata::legacy(),
            "the complete manual descriptor keeps explicit/descriptor/normal metadata",
        );
        assert_eq!(view.capability, None);
        assert_eq!(view.native_impl, env!("CARGO_PKG_NAME"));
        assert_eq!(view.origin, module_path!());
    }

    #[test]
    fn inventory_registration_metadata_reaches_entry_view_unchanged() {
        let table = BifTable::new();
        let bif_ref = table
            .lookup("erlang", "+", 2)
            .expect("erlang:+/2 inventory registration");
        let registration = table.entry(bif_ref).expect("inventory entry");
        let view = table.entry_view(bif_ref).expect("inventory entry view");

        assert_eq!(
            view.cost_model.evaluate(&[]),
            registration.cost_model.evaluate(&[])
        );
        assert_eq!(
            view.cost_model.expression(),
            registration.cost_model.expression()
        );
        assert_eq!(view.cost_metadata, registration.cost_metadata);
        assert_eq!(view.capability, registration.capability);
        assert_eq!(view.native_impl, registration.native_impl);
        assert_eq!(view.origin, registration.origin);
        assert!(std::ptr::fn_addr_eq(view.func, registration.func));
    }

    fn dynamic_test_cost(_args: &[Term]) -> u32 {
        9
    }

    #[test]
    fn structured_extension_preserves_metadata_callback_dispatch_and_cost() {
        let mut table = BifTable::new();
        let metadata = dreamvm_error::BifCostMetadata::defaulted(
            dreamvm_error::ReductionChargeOwner::DispatchDescriptorAndContinuation,
            dreamvm_error::BifSchedule::DirtyIo,
        );
        table.extend_entries([BifRegistration {
            module: "metadata_test",
            function: "structured",
            arity: 1,
            cost_model: dreamvm_error::BifCostModel::NativeCallback {
                callback: dynamic_test_cost,
                expression: "9",
            },
            cost_metadata: metadata,
            func: dummy_bif,
            capability: Some("metadata-test"),
            visibility: BifVisibility::Public,
            native_impl: "metadata-test-crate",
            origin: "metadata_test::structured",
        }]);

        assert!(
            table.lookup("metadata_test", "structured", 1).is_none(),
            "a disabled structured extension reserves a slot without becoming visible",
        );
        table.extend_entries([test_registration(
            "metadata_test",
            "structured",
            1,
            4,
            dummy_bif,
        )]);
        assert!(
            table.lookup("metadata_test", "structured", 1).is_some(),
            "a capability-disabled row must not change admitted duplicate selection",
        );

        let mut table = BifTable::with_capabilities(&["metadata-test"]);
        table.extend_entries([BifRegistration {
            module: "metadata_test",
            function: "structured",
            arity: 1,
            cost_model: dreamvm_error::BifCostModel::NativeCallback {
                callback: dynamic_test_cost,
                expression: "9",
            },
            cost_metadata: metadata,
            func: dummy_bif,
            capability: Some("metadata-test"),
            visibility: BifVisibility::Public,
            native_impl: "metadata-test-crate",
            origin: "metadata_test::structured",
        }]);

        let bif_ref = table
            .lookup("metadata_test", "structured", 1)
            .expect("structured extension resolves");
        let view = table.entry_view(bif_ref).expect("structured entry view");
        assert_eq!(view.cost_metadata, metadata);
        assert_eq!(view.capability, Some("metadata-test"));
        assert_eq!(view.native_impl, "metadata-test-crate");
        assert_eq!(view.origin, "metadata_test::structured");
        assert_eq!(view.cost_model.expression(), Some("9"));

        let arg = Term::from(42i64);
        assert_eq!(table.reduction_cost(bif_ref, std::slice::from_ref(&arg)), 9);
        let result = table
            .dispatch(bif_ref, std::slice::from_ref(&arg))
            .into_sync_result()
            .expect("structured metadata must not alter dispatch");
        assert_eq!(result, arg);
    }

    #[test]
    fn dispatch_ext_entry_calls_registered_function() {
        let mut table = BifTable::new();
        table.extend_entries([test_registration(
            "lists",
            "last",
            1u32,
            5u32,
            dummy_bif as BifFn,
        )]);
        let bif_ref = table
            .lookup("lists", "last", 1)
            .expect("lists:last/1 must resolve");
        let arg = Term::from(42i64);
        let bif_return = table.dispatch(bif_ref, std::slice::from_ref(&arg));
        let result = match bif_return {
            dreamvm_error::NativeOutcome::Return(t) => t,
            _ => panic!("expected NativeOutcome::Return from dummy_bif"),
        };
        assert_eq!(result, arg, "dummy_bif returns the first argument");
    }

    /// A BIF body that always panics -- stands in for a registration stub
    /// (`unreachable!`/`todo!`) or a latent `unwrap` that a user `.beam` can
    /// reach through the registry-shim dispatch path. The live instance was
    /// `put(foo, bar).` in the dreamvm erl REPL, whose pdict body panicked
    /// before it was converted to a typed error; this test guards the general
    /// case at the dispatch boundary so the NEXT panicking body cannot crash
    /// the VM either.
    fn panicking_bif(_args: &[Term]) -> dreamvm_error::NativeOutcome {
        panic!("simulated BIF-body panic reachable from user bytecode");
    }

    #[test]
    fn dispatch_isolates_a_panicking_bif_body_into_a_typed_error() {
        // Pre-fix: `(func)(args)` ran without catch_unwind, so this panic
        // unwound through dispatch -> the scheduler thread -> killed the VM
        // (the test process aborts). Post-fix: dispatch catches the panic and
        // returns `Err(error:rust_panic)`, the test survives, and the
        // interpreter's `Err(exc)` arm crashes only the offending process.
        let mut table = BifTable::new();
        table.extend_entries([test_registration(
            "erlang",
            "dream_panicking_test_bif",
            0u32,
            1u32,
            panicking_bif as BifFn,
        )]);
        let bif_ref = table
            .lookup("erlang", "dream_panicking_test_bif", 0)
            .expect("the panicking test BIF must resolve after extend");

        let result = table.dispatch(bif_ref, &[]);

        let exc = result.into_sync_result().expect_err(
            "a panicking BIF body must surface as Err(Exception), not unwind through dispatch",
        );
        assert_eq!(
            exc.class,
            dreamvm_error::Class::Error,
            "an isolated BIF-body panic raises class error (OTP NIF-panic discipline)"
        );
        match exc.value.view() {
            dreamvm_term::ReprView::Atom(a) => assert_eq!(
                a.atom().as_str(),
                "rust_panic",
                "the isolated panic must raise error:rust_panic"
            ),
            other => panic!("expected an atom reason, got {other:?}"),
        }
    }

    // -----------------------------------------------------------------------
    // The isolated panic must NAME itself.
    //
    // `error:rust_panic` is a bare atom, and the daemon's panic hook stays
    // silent for a panic a caught-dispatch guard is about to isolate
    // (resilience.md P6), so the `tracing` event raised beside the exception is
    // the only place the payload survives. The test above proves a panic is
    // caught; it passes just as happily when the payload is thrown away. This
    // one asserts the message reaches the diagnostic.
    //
    // A scoped subscriber (`with_default`) records the event without touching
    // the process-global subscriber. `rebuild_interest_cache()` inside the
    // scope is load-bearing and not ceremony: the `event!` macro consults the
    // per-callsite cached `Interest` and the process-wide `MAX_LEVEL` BEFORE
    // any dispatcher, and with no global subscriber installed both are set
    // against `Dispatch::none` -- so the event is dropped before the scoped
    // subscriber is ever asked. tracing-core 0.1.36 makes the rebuild resolve
    // to OUR subscriber: thread-local `set_default` never calls
    // `register_dispatch`, so `Dispatchers::rebuilder()` stays `JustOne`, and
    // `JustOne` walks `dispatcher::get_default` -- this thread's scoped
    // default. Raising the global MAX_LEVEL is the only process-wide effect,
    // and it can only make other tests emit more.
    // -----------------------------------------------------------------------

    /// A BIF body whose panic payload is a formatted `String` rather than a
    /// `&'static str`, so the test covers the arm a real formatted `unwrap`
    /// message lands in (the live instance was `failed printing to stdout:
    /// Broken pipe (os error 32)`).
    fn panicking_bif_with_formatted_payload(_args: &[Term]) -> dreamvm_error::NativeOutcome {
        panic!("panic payload carrying detail {}", 32_u32);
    }

    #[derive(Default)]
    struct CapturedEvent {
        level: Option<tracing::Level>,
        panic_field: Option<String>,
    }

    struct PanicFieldVisitor {
        captured: CapturedEvent,
    }

    impl tracing::field::Visit for PanicFieldVisitor {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            if field.name() == "panic" {
                self.captured.panic_field = Some(format!("{value:?}"));
            }
        }

        fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
            if field.name() == "panic" {
                self.captured.panic_field = Some(value.to_string());
            }
        }
    }

    struct CapturingSubscriber {
        events: std::sync::Arc<std::sync::Mutex<Vec<CapturedEvent>>>,
    }

    impl tracing::Subscriber for CapturingSubscriber {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }

        fn max_level_hint(&self) -> Option<tracing::level_filters::LevelFilter> {
            Some(tracing::level_filters::LevelFilter::TRACE)
        }

        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }

        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

        fn event(&self, event: &tracing::Event<'_>) {
            let mut visitor = PanicFieldVisitor {
                captured: CapturedEvent {
                    level: Some(*event.metadata().level()),
                    ..CapturedEvent::default()
                },
            };
            event.record(&mut visitor);
            self.events
                .lock()
                .expect("capture lock")
                .push(visitor.captured);
        }

        fn enter(&self, _: &tracing::span::Id) {}

        fn exit(&self, _: &tracing::span::Id) {}
    }

    #[test]
    fn an_isolated_bif_panic_reports_its_payload_in_the_diagnostic() {
        let mut table = BifTable::new();
        table.extend_entries([
            test_registration(
                "erlang",
                "dream_panic_payload_str_test_bif",
                0u32,
                1u32,
                panicking_bif as BifFn,
            ),
            test_registration(
                "erlang",
                "dream_panic_payload_string_test_bif",
                0u32,
                1u32,
                panicking_bif_with_formatted_payload as BifFn,
            ),
        ]);
        let str_bif = table
            .lookup("erlang", "dream_panic_payload_str_test_bif", 0)
            .expect("the &str-payload test BIF must resolve after extend");
        let string_bif = table
            .lookup("erlang", "dream_panic_payload_string_test_bif", 0)
            .expect("the String-payload test BIF must resolve after extend");

        let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let subscriber = CapturingSubscriber {
            events: std::sync::Arc::clone(&events),
        };
        tracing::subscriber::with_default(subscriber, || {
            tracing::callsite::rebuild_interest_cache();
            // The default panic hook prints each payload to stderr. Left alone
            // on purpose: `std::panic::set_hook` is process-global, and this
            // crate's tests share one process under `cargo test`, so silencing
            // it here would swallow a sibling test's panic.
            let _ = table.dispatch(str_bif, &[]);
            let _ = table.dispatch(string_bif, &[]);
        });

        let events = events.lock().expect("capture lock");
        let panics: Vec<&str> = events
            .iter()
            .filter(|event| event.level == Some(tracing::Level::ERROR))
            .filter_map(|event| event.panic_field.as_deref())
            .collect();

        // Pre-fix both arms bound no `panic` field at all, so this vector was
        // empty and every assertion below failed.
        assert_eq!(
            panics.len(),
            2,
            "each isolated BIF-body panic must raise exactly one ERROR event              carrying a `panic` field, got {panics:?}"
        );
        assert!(
            panics[0].contains("simulated BIF-body panic reachable from user bytecode"),
            "a `&str` panic payload must reach the diagnostic verbatim, got {:?}",
            panics[0]
        );
        assert!(
            panics[1].contains("panic payload carrying detail 32"),
            "a formatted `String` panic payload must reach the diagnostic verbatim, got {:?}",
            panics[1]
        );
    }

    #[test]
    fn a_non_string_panic_payload_is_named_rather_than_rendered() {
        // `panic_any` with a non-string payload is the one shape `std` cannot
        // give us a message for. Report that fact rather than an empty field,
        // so an operator can tell "no message" from "message lost".
        let payload = std::panic::catch_unwind(|| std::panic::panic_any(7_u32))
            .expect_err("panic_any must unwind");
        assert_eq!(
            panic_payload_message(&*payload),
            "<non-string panic payload>"
        );

        let payload = std::panic::catch_unwind(|| panic!("borrowed literal"))
            .expect_err("panic! must unwind");
        assert_eq!(panic_payload_message(&*payload), "borrowed literal");

        let payload = std::panic::catch_unwind(|| panic!("owned {}", "format"))
            .expect_err("panic! must unwind");
        assert_eq!(panic_payload_message(&*payload), "owned format");
    }

    #[test]
    #[should_panic(expected = "duplicate BIF registration for lists:reverse/1")]
    fn extend_strict_rejects_duplicate_mfa() {
        // extend_strict panics on duplicate MFA -- strict registration invariant.
        let mut table = BifTable::new();
        table.extend_strict([test_registration(
            "lists",
            "reverse",
            1u32,
            5u32,
            dummy_bif as BifFn,
        )]);
        table.extend_strict([test_registration(
            "lists",
            "reverse",
            1u32,
            5u32,
            dummy_bif as BifFn,
        )]);
    }

    #[test]
    fn structured_extension_skips_duplicate_mfa_silently() {
        // The non-strict structured path silently skips already-registered
        // MFAs. This is the aggregate-facade first-selected-wins behavior.
        let mut table = BifTable::new();
        table.extend_entries([test_registration(
            "lists",
            "reverse",
            1u32,
            5u32,
            dummy_bif as BifFn,
        )]);
        let len_after_first = table.total_len();
        // Second extend with same MFA should silently skip, not panic.
        table.extend_entries([test_registration(
            "lists",
            "reverse",
            1u32,
            5u32,
            dummy_bif as BifFn,
        )]);
        assert_eq!(
            table.total_len(),
            len_after_first,
            "duplicate structured extension must not push an extra entry"
        );
    }

    #[test]
    fn total_len_includes_both_inventory_and_ext() {
        let mut table = BifTable::new();
        let before = table.total_len();
        assert!(
            before > 0,
            "fresh BifTable must have inventory-collected entries from #[bif] in this crate"
        );
        table.extend_entries([test_registration(
            "crypto",
            "hash",
            2u32,
            10u32,
            dummy_bif as BifFn,
        )]);
        assert_eq!(
            table.total_len(),
            before + 1,
            "after extend with one entry, total_len must be inventory_len + 1"
        );
    }

    // -----------------------------------------------------------------------
    // extend_process_bif_resolver: process BIF sentinel indices are
    // resolvable via resolve_bif but NOT via lookup (runtime dispatch path)
    // -----------------------------------------------------------------------

    fn atom(s: &str) -> erly_symbols::Atom {
        erly_symbols::Atom::from_utf8(s.as_bytes()).expect("valid atom")
    }

    #[test]
    fn extend_process_bif_resolver_makes_process_bif_resolvable_via_resolve_bif() {
        // After extend_process_bif_resolver, resolve_bif returns Some for
        // erlang:self/0. This closes the latent IrError::UnknownBif gap
        // described in the BifTable::resolve_bif backlog entry.
        use dreamvm_term::BifResolver;
        let mut table = BifTable::new();
        table.extend_process_bif_resolver();
        let bif_ref = table.resolve_bif(&atom("erlang"), &atom("self"), 0);
        assert!(
            bif_ref.is_some(),
            "erlang:self/0 must resolve via resolve_bif after extend_process_bif_resolver"
        );
    }

    #[test]
    fn extend_process_bif_resolver_does_not_affect_lookup() {
        // The runtime dispatch path (BifTable::lookup) must NOT return Some
        // for process BIFs -- that would bypass ProcessBifCtx and dispatch
        // the sentinel through BifFn, which panics.
        let mut table = BifTable::new();
        table.extend_process_bif_resolver();
        let bif_ref = table.lookup("erlang", "self", 0);
        assert!(
            bif_ref.is_none(),
            "erlang:self/0 must NOT appear in lookup() -- runtime dispatch goes via ProcessBifCtx"
        );
    }

    #[test]
    fn extend_process_bif_resolver_sentinel_index_is_in_sentinel_range() {
        // Sentinel BifRef indices must be >= PROCESS_BIF_SENTINEL_BASE so
        // BifTable::dispatch detects and panics on them if ever called.
        use dreamvm_term::BifResolver;
        let mut table = BifTable::new();
        table.extend_process_bif_resolver();
        let bif_ref = table
            .resolve_bif(&atom("erlang"), &atom("self"), 0)
            .expect("erlang:self/0 must resolve");
        assert!(
            bif_ref.index() >= super::PROCESS_BIF_SENTINEL_BASE,
            "process BIF sentinel BifRef index {} must be >= PROCESS_BIF_SENTINEL_BASE {}",
            bif_ref.index(),
            super::PROCESS_BIF_SENTINEL_BASE,
        );
    }

    #[test]
    fn process_bif_index_resolution_matches_process_table_slots() {
        use dreamvm_term::BifResolver;
        let mut table = BifTable::new();
        table.extend_process_bif_resolver();
        let process_bifs = crate::process::ProcessBifTable::new();

        for entry in crate::process::PROCESS_BIF_REGISTRY.iter() {
            let index = table
                .resolve_process_bif_index(&atom(entry.module), &atom(entry.function), entry.arity)
                .unwrap_or_else(|| {
                    panic!(
                        "{}:{}/{} must resolve to a process-BIF table index",
                        entry.module, entry.function, entry.arity
                    )
                });
            assert_eq!(
                process_bifs.lookup(entry.module, entry.function, entry.arity),
                Some(index as usize),
                "{}:{}/{} resolver index must match ProcessBifTable slot",
                entry.module,
                entry.function,
                entry.arity,
            );
        }
    }

    #[test]
    fn extend_process_bif_resolver_covers_representative_mfas() {
        // Spot-check representative process BIFs via the resolver path.
        use dreamvm_term::BifResolver;
        let mut table = BifTable::new();
        table.extend_process_bif_resolver();
        for (m, f, a) in [
            ("erlang", "self", 0),
            ("erlang", "node", 0),
            ("erlang", "send", 2),
            ("erlang", "spawn", 3),
            ("erlang", "spawn_link", 3),
            ("erlang", "exit", 2),
            ("erlang", "monitor", 2),
            ("erlang", "link", 1),
            ("erlang", "whereis", 1),
        ] {
            assert!(
                table.resolve_bif(&atom(m), &atom(f), a).is_some(),
                "{m}:{f}/{a} must resolve via resolve_bif after extend_process_bif_resolver"
            );
        }
    }

    #[test]
    fn extend_process_bif_resolver_total_len_is_unchanged() {
        // extend_process_bif_resolver must not alter total_len() (no ext entries
        // are added -- only the resolver-only map is populated).
        let mut table = BifTable::new();
        let before = table.total_len();
        table.extend_process_bif_resolver();
        let after = table.total_len();
        assert_eq!(
            before, after,
            "total_len must not change after extend_process_bif_resolver (resolver-only)"
        );
    }

    // -----------------------------------------------------------------------
    // is_pdict_bif: HashSet membership check replaces per-call string compare.
    //
    // The set is pre-computed at BifTable::new() from the registered pdict
    // MFAs. All seven pdict MFAs carry #[bif] registrations; one missing
    // from the registry produces a startup tracing::warn! and is absent
    // from the set.
    // -----------------------------------------------------------------------

    #[test]
    fn is_pdict_bif_returns_true_for_erlang_get_1() {
        // erlang:get/1 has a #[bif] registration (IR-lowering BifRef +
        // erlang:is_builtin/3 compat). It must be in the pdict set.
        let table = BifTable::new();
        let bif_ref = table
            .lookup("erlang", "get", 1)
            .expect("erlang:get/1 must be registered");
        assert!(
            table.is_pdict_bif(bif_ref),
            "is_pdict_bif must return true for erlang:get/1"
        );
    }

    #[test]
    fn is_pdict_bif_returns_true_for_erlang_put_2() {
        // erlang:put/2 has a #[bif] registration (erlang:is_builtin/3 compat).
        let table = BifTable::new();
        let bif_ref = table
            .lookup("erlang", "put", 2)
            .expect("erlang:put/2 must be registered");
        assert!(
            table.is_pdict_bif(bif_ref),
            "is_pdict_bif must return true for erlang:put/2"
        );
    }

    #[test]
    fn bif_may_trap_true_for_connect_node_false_for_arith() {
        // #208: connect_node/1 traps (enqueues a dial + suspends); erlang:+/2
        // never traps. The JIT keys its trapping-BIF reject on this predicate.
        let table = BifTable::new();
        let connect = table
            .lookup("dreamvm_internal", "connect_node", 1)
            .expect("dreamvm_internal:connect_node/1 must be registered");
        assert!(
            table.bif_may_trap(connect),
            "bif_may_trap must be true for the trapping connect_node/1"
        );
        let plus = table
            .lookup("erlang", "+", 2)
            .expect("erlang:+/2 must be registered");
        assert!(
            !table.bif_may_trap(plus),
            "bif_may_trap must be false for the non-trapping erlang:+/2"
        );
    }

    #[test]
    fn bif_may_trap_uses_dirty_scheduling_metadata_for_extensions() {
        let mut table = BifTable::new();
        table.extend_entries([
            BifRegistration::manual(
                "metadata_test",
                "normal",
                1,
                0,
                dummy_bif,
                dreamvm_error::BifCostMetadata::legacy(),
                env!("CARGO_PKG_NAME"),
                module_path!(),
            ),
            BifRegistration::manual(
                "metadata_test",
                "dirty",
                1,
                0,
                dummy_bif,
                dreamvm_error::BifCostMetadata::defaulted(
                    dreamvm_error::ReductionChargeOwner::DispatchDescriptorAndContinuation,
                    dreamvm_error::BifSchedule::DirtyCpu,
                ),
                env!("CARGO_PKG_NAME"),
                module_path!(),
            ),
        ]);

        let normal = table.lookup("metadata_test", "normal", 1).unwrap();
        let dirty = table.lookup("metadata_test", "dirty", 1).unwrap();
        assert!(!table.bif_may_trap(normal));
        assert!(table.bif_may_trap(dirty));
    }

    #[test]
    fn every_declared_dirty_schedule_is_conservatively_jit_rejected() {
        let mut table = BifTable::new();
        table.extend_entries([BifRegistration {
            module: "jit_dirty_probe",
            function: "run",
            arity: 0,
            cost_model: dreamvm_error::BifCostModel::Constant(1),
            func: dummy_bif,
            cost_metadata: dreamvm_error::BifCostMetadata::declared(
                dreamvm_error::DeclaredBifCostProvenance::Explicit,
                dreamvm_error::ReductionChargeOwner::DispatchDescriptor,
                dreamvm_error::BifSchedule::DirtyCpu,
                dreamvm_error::NativeAuthoringSurface::DreamBif,
                dreamvm_error::DeclaredBifCostKind::Literal,
                Some("1"),
            ),
            capability: None,
            visibility: BifVisibility::Public,
            native_impl: "jit-dirty-probe",
            origin: "dispatch::tests",
        }]);
        let dirty = table
            .lookup("jit_dirty_probe", "run", 0)
            .expect("dirty probe is registered");
        assert!(
            table.bif_may_trap(dirty),
            "schedule metadata must keep every dirty BIF out of JIT BIF shims"
        );
    }

    #[test]
    fn runtime_rustler_dirty_extension_without_companion_is_rejected() {
        let registration = BifRegistration {
            module: "invalid_rustler_extension",
            function: "run",
            arity: 0,
            cost_model: dreamvm_error::BifCostModel::Constant(1),
            func: dummy_bif,
            cost_metadata: dreamvm_error::BifCostMetadata::declared(
                dreamvm_error::DeclaredBifCostProvenance::Explicit,
                dreamvm_error::ReductionChargeOwner::DispatchDescriptor,
                dreamvm_error::BifSchedule::DirtyIo,
                dreamvm_error::NativeAuthoringSurface::Rustler,
                dreamvm_error::DeclaredBifCostKind::Literal,
                Some("1"),
            ),
            capability: None,
            visibility: BifVisibility::Public,
            native_impl: "invalid-rustler-extension",
            origin: "dispatch::tests",
        };
        let mut table = BifTable::new();
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                table.extend_entries([registration]);
            }))
            .is_err(),
            "a Rustler dirty body cannot be appended without its linked companion"
        );
    }

    #[test]
    fn is_pdict_bif_returns_false_for_non_pdict_bif() {
        // erlang:+/2 is a normal arithmetic BIF, not a pdict op.
        // It is registered in every test binary that links dreamvm-bif-erlang.
        let table = BifTable::new();
        let bif_ref = table
            .lookup("erlang", "+", 2)
            .expect("erlang:+/2 must be registered");
        assert!(
            !table.is_pdict_bif(bif_ref),
            "is_pdict_bif must return false for erlang:+/2"
        );
    }

    #[test]
    fn all_seven_pdict_mfas_are_registered_and_in_the_pdict_set() {
        // Every pdict MFA in OTP's bif.tab must have a #[bif] registration
        // (is_builtin/3 + function_exported/3 BEAM compat) and be in the
        // pre-computed pdict set. A missing registration is the exact
        // condition the startup tracing::warn! in BifTable::new flags;
        // this test makes the gap a hard failure instead of log noise.
        let table = BifTable::new();
        for &(f, a) in &[
            ("get", 0),
            ("get", 1),
            ("put", 2),
            ("erase", 0),
            ("erase", 1),
            ("get_keys", 0),
            ("get_keys", 1),
        ] {
            let bif_ref = table
                .lookup("erlang", f, a)
                .unwrap_or_else(|| panic!("erlang:{f}/{a} must be registered"));
            assert!(
                table.is_pdict_bif(bif_ref),
                "is_pdict_bif must return true for erlang:{f}/{a}"
            );
        }
    }

    #[test]
    fn is_pdict_bif_returns_false_for_unregistered_bifref() {
        // A BifRef well past the end of the inventory is not in the pdict set.
        let table = BifTable::new();
        let out_of_range = BifRef::new(table.inventory_len() as u32 + 9999);
        assert!(
            !table.is_pdict_bif(out_of_range),
            "is_pdict_bif must return false for an out-of-range BifRef"
        );
    }
}

#[cfg(all(test, feature = "term-heap-kernel-migration"))]
mod selected_tests {
    use super::*;
    use dreamvm_bif_traits::{
        BifArgAccessRejection, NativeCallBackend, NativeCallBrand, RegionTermRefPairVisitor,
        RegionTermRefVisitor, TermScope, TermScopeBackend,
    };

    struct EmptyArgs;

    impl TermScopeBackend for EmptyArgs {
        fn argument_count(&self) -> usize {
            0
        }

        fn with_argument(
            &self,
            index: usize,
            _visitor: &mut dyn RegionTermRefVisitor,
        ) -> Result<(), BifArgAccessRejection> {
            Err(BifArgAccessRejection::OutOfRange { index, len: 0 })
        }

        fn with_argument_pair(
            &self,
            left: usize,
            _right: usize,
            _visitor: &mut dyn RegionTermRefPairVisitor,
        ) -> Result<(), BifArgAccessRejection> {
            Err(BifArgAccessRejection::OutOfRange {
                index: left,
                len: 0,
            })
        }

        fn argument_structural_len(&self, index: usize) -> Result<u32, BifArgAccessRejection> {
            Err(BifArgAccessRejection::OutOfRange { index, len: 0 })
        }
    }

    #[derive(Default)]
    struct RecordingCall {
        exception: Option<ExceptionSpec>,
    }

    impl NativeCallBackend for RecordingCall {
        fn retain_pin(
            &mut self,
            _value: dreamvm_term::RegionSetPinnedTerm,
        ) -> Result<usize, dreamvm_bif_traits::NativeCallBackendRejection> {
            Err(dreamvm_bif_traits::NativeCallBackendRejection::Invariant)
        }

        fn install_return_argument(&mut self, _index: usize) -> bool {
            false
        }

        fn install_return_term(&mut self, _value: dreamvm_term::RegionSetPinnedTerm) -> bool {
            false
        }

        fn install_return_build(
            &mut self,
            _arguments: &[usize],
            _pins: &[usize],
            _plan: dreamvm_term::PreparedTermBuildPlan,
        ) -> Result<(), dreamvm_bif_traits::NativeCallBackendRejection> {
            Err(dreamvm_bif_traits::NativeCallBackendRejection::Invariant)
        }

        fn install_exception(
            &mut self,
            exception: ExceptionSpec,
            _value: Option<dreamvm_term::RegionSetPinnedTerm>,
        ) -> bool {
            self.exception = Some(exception);
            true
        }
    }

    fn raises_badarg<'call>(
        call: &mut NativeCall<'call>,
        _args: BifArgs<'call>,
    ) -> NativeOutcome<'call> {
        call.raise(ExceptionSpec::Badarg)
            .expect("exception terminal installs")
    }

    fn panics<'call>(_call: &mut NativeCall<'call>, _args: BifArgs<'call>) -> NativeOutcome<'call> {
        panic!("selected probe panic")
    }

    fn panics_after_terminal<'call>(
        call: &mut NativeCall<'call>,
        _args: BifArgs<'call>,
    ) -> NativeOutcome<'call> {
        let _ = call.raise(ExceptionSpec::Badarg);
        panic!("selected probe panic after terminal")
    }

    fn panicking_cost(_args: BifArgs<'_>) -> u32 {
        panic!("selected cost panic")
    }

    inventory::submit! {
        BifRegistration {
            module: "dreamvm_internal",
            function: "connect_node",
            arity: 1,
            cost_model: BifCostModel::Constant(1),
            func: raises_badarg,
            cost_metadata: dreamvm_error::BifCostMetadata::legacy(),
            capability: None,
            visibility: BifVisibility::Public,
            native_impl: "dreamvm-bif-erlang",
            origin: "dispatch::selected_tests::connect_node",
        }
    }

    inventory::submit! {
        BifRegistration {
            module: "selected_capability_probe",
            function: "run",
            arity: 0,
            cost_model: BifCostModel::Constant(1),
            func: raises_badarg,
            cost_metadata: dreamvm_error::BifCostMetadata::legacy(),
            capability: Some("selected-probe"),
            visibility: BifVisibility::Public,
            native_impl: "dreamvm-bif-erlang",
            origin: "dispatch::selected_tests::capability",
        }
    }

    fn registration(function: &'static str, func: BifFn, cost_model: BifCostModel) -> BifEntry {
        BifRegistration {
            module: "selected_dispatch_probe",
            function,
            arity: 0,
            cost_model,
            func,
            cost_metadata: dreamvm_error::BifCostMetadata::legacy(),
            capability: None,
            visibility: BifVisibility::Public,
            native_impl: "dreamvm-bif-erlang",
            origin: "dispatch::selected_tests",
        }
    }

    fn lexical_call<'call>(
        brand: &'call NativeCallBrand,
        args: &'call EmptyArgs,
        backend: &'call mut RecordingCall,
    ) -> (NativeCall<'call>, BifArgs<'call>) {
        let scope = TermScope::from_backend(brand, args);
        (
            NativeCall::from_backend(brand, backend),
            BifArgs::from_scope(scope),
        )
    }

    #[test]
    fn selected_dispatch_and_cost_share_one_lexical_operand_cohort() {
        let mut table = BifTable::new();
        table.extend_entries([registration(
            "raise",
            raises_badarg,
            BifCostModel::Constant(7),
        )]);
        let bif = table
            .lookup("selected_dispatch_probe", "raise", 0)
            .expect("selected registration resolves");
        let brand = NativeCallBrand::new();
        let arguments = EmptyArgs;
        let mut backend = RecordingCall::default();
        let (mut call, args) = lexical_call(&brand, &arguments, &mut backend);
        assert_eq!(table.reduction_cost(bif, args).unwrap(), 7);
        assert!(matches!(
            table.dispatch(bif, &mut call, args).unwrap(),
            NativeOutcome::Except(_)
        ));
        drop(call);
        assert_eq!(backend.exception, Some(ExceptionSpec::Badarg));
    }

    #[test]
    fn panic_isolation_installs_rust_panic_or_returns_a_typed_fault() {
        let mut table = BifTable::new();
        table.extend_entries([
            registration("panic", panics, BifCostModel::Constant(1)),
            registration(
                "panic_after_terminal",
                panics_after_terminal,
                BifCostModel::Constant(1),
            ),
            registration(
                "cost_panic",
                raises_badarg,
                BifCostModel::NativeCallback {
                    callback: panicking_cost,
                    expression: "panic",
                },
            ),
        ]);

        let brand = NativeCallBrand::new();
        let arguments = EmptyArgs;
        let mut backend = RecordingCall::default();
        let (mut call, args) = lexical_call(&brand, &arguments, &mut backend);
        let panic_bif = table.lookup("selected_dispatch_probe", "panic", 0).unwrap();
        assert!(matches!(
            table.dispatch(panic_bif, &mut call, args).unwrap(),
            NativeOutcome::Except(_)
        ));
        drop(call);
        assert_eq!(backend.exception, Some(ExceptionSpec::RustPanic));

        let brand = NativeCallBrand::new();
        let mut backend = RecordingCall::default();
        let (mut call, args) = lexical_call(&brand, &arguments, &mut backend);
        let terminal_bif = table
            .lookup("selected_dispatch_probe", "panic_after_terminal", 0)
            .unwrap();
        assert!(matches!(
            table.dispatch(terminal_bif, &mut call, args),
            Err(StatelessDispatchFault::PanicAfterTerminal { .. })
        ));
        drop(call);

        let cost_bif = table
            .lookup("selected_dispatch_probe", "cost_panic", 0)
            .unwrap();
        assert!(matches!(
            table.reduction_cost(cost_bif, args),
            Err(StatelessDispatchFault::CostCallbackPanicked { .. })
        ));
        assert!(matches!(
            table.reduction_cost(BifRef::new(PROCESS_BIF_SENTINEL_BASE), args),
            Err(StatelessDispatchFault::ProcessBifSentinel { .. })
        ));
    }

    #[test]
    fn selected_table_rejects_dirty_registration() {
        let mut dirty = registration("dirty", raises_badarg, BifCostModel::Constant(1));
        dirty.cost_metadata = dreamvm_error::BifCostMetadata::declared(
            dreamvm_error::DeclaredBifCostProvenance::Explicit,
            dreamvm_error::ReductionChargeOwner::DispatchDescriptor,
            dreamvm_error::BifSchedule::DirtyCpu,
            dreamvm_error::NativeAuthoringSurface::DreamBif,
            dreamvm_error::DeclaredBifCostKind::Literal,
            Some("1"),
        );
        let mut table = BifTable::new();
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                table.extend_entries([dirty]);
            }))
            .is_err()
        );
    }

    #[test]
    fn selected_table_preserves_dense_metadata_and_abi_contracts() {
        let disabled = BifTable::new();
        let enabled = BifTable::with_capabilities(&["selected-probe"]);
        let descriptors: Vec<_> = (0..disabled.inventory_len())
            .map(|index| {
                let view = disabled
                    .entry_view(BifRef::new(index as u32))
                    .expect("selected inventory remains dense");
                (
                    view.module,
                    view.function,
                    view.arity,
                    view.capability,
                    view.visibility,
                    view.native_impl,
                    view.origin,
                )
            })
            .collect();
        assert!(descriptors.windows(2).all(|pair| pair[0] <= pair[1]));

        assert!(
            disabled
                .lookup("selected_capability_probe", "run", 0)
                .is_none()
        );
        let enabled_capability = enabled
            .lookup("selected_capability_probe", "run", 0)
            .expect("selected capability admits its stable row");
        assert_eq!(
            disabled.entry_view(enabled_capability).unwrap().capability,
            Some("selected-probe")
        );
        assert_ne!(
            disabled.abi_fingerprint().unwrap(),
            enabled.abi_fingerprint().unwrap()
        );

        let plus = disabled.lookup("erlang", "+", 2).unwrap();
        assert!(disabled.int_fast_op(plus).is_some());
        let connect = disabled
            .lookup("dreamvm_internal", "connect_node", 1)
            .unwrap();
        assert!(disabled.bif_may_trap(connect));
        assert!(!disabled.bif_may_trap(plus));
    }

    #[test]
    fn selected_extension_resolves_the_embedded_overlay_once() {
        static ROWS: [dreamvm_error::EmbeddedBifCost; 1] = [dreamvm_error::EmbeddedBifCost {
            pole: dreamvm_error::BifCostPole::Stateless,
            module: "selected_overlay_probe",
            function: "run",
            arity: 0,
            native_impl: "selected-overlay-native",
            origin: "selected_overlay::run",
            cost: 37,
        }];
        let mut table =
            BifTable::with_capabilities_and_cost_overlay(&[], EmbeddedBifCostOverlay::new(&ROWS));
        table.extend_entries([BifRegistration {
            module: "selected_overlay_probe",
            function: "run",
            arity: 0,
            cost_model: BifCostModel::Constant(1),
            func: raises_badarg,
            cost_metadata: dreamvm_error::BifCostMetadata::declared(
                dreamvm_error::DeclaredBifCostProvenance::Default,
                dreamvm_error::ReductionChargeOwner::DispatchDescriptor,
                dreamvm_error::BifSchedule::Normal,
                dreamvm_error::NativeAuthoringSurface::DreamBif,
                dreamvm_error::DeclaredBifCostKind::Default,
                None,
            ),
            capability: None,
            visibility: BifVisibility::Public,
            native_impl: "selected-overlay-native",
            origin: "selected_overlay::run",
        }]);

        let bif = table.lookup("selected_overlay_probe", "run", 0).unwrap();
        let brand = NativeCallBrand::new();
        let arguments = EmptyArgs;
        let args = BifArgs::from_scope(TermScope::from_backend(&brand, &arguments));
        assert_eq!(table.reduction_cost(bif, args).unwrap(), 37);
        assert_eq!(
            table.entry_view(bif).unwrap().resolved_cost_provenance,
            ResolvedBifCostProvenance::EmbeddedOverlay
        );
    }
}
