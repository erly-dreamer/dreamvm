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

use std::sync::{LazyLock, OnceLock};

#[cfg(feature = "test-observability")]
thread_local! {
    static APPEND_TEST_COST_EVALUATIONS: std::cell::Cell<u64> = const {
        std::cell::Cell::new(0)
    };
}

use dreamvm_bif_traits::{
    BifArgs, BifCostModel, BifRegistration, BifSchedule, BifVisibility, EmbeddedBifCostOverlay,
    ExceptionSpec, NativeAuthoringSurface, NativeCall, NativeCallInstallRejection, NativeOutcome,
    ResolvedBifCostProvenance,
};

use dreamvm_term::{BifRef, BifResolver, BifSymbolizer};

use erly_symbols::Atom;
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};
use sha2::{Digest, Sha256};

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

// ---------------------------------------------------------------------------
// BifFn
// ---------------------------------------------------------------------------

pub use dreamvm_bif_traits::BifFn;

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

// --- math:* shims (selected native libm authority).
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

#[cfg(feature = "test-observability")]
fn argument_dependent_append_test_cost(args: BifArgs<'_>) -> u32 {
    APPEND_TEST_COST_EVALUATIONS.with(|evaluations| {
        evaluations.set(evaluations.get().saturating_add(1));
    });
    let left_is_nil = args
        .with_term_ref(0, |left| left.is_nil())
        .expect("canonical append receives its left argument");
    if left_is_nil { 2 } else { 7 }
}

/// Original OTP dispatch behavior for call entry and saved-call activation.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SavedCallDispatch {
    /// No OTP builtin scheduling policy applies to this registration.
    Unclassified,
    /// OTP invokes this builtin through its light-BIF reduction checkpoint.
    Ordinary,
    /// OTP invokes this builtin without the light-BIF reduction checkpoint.
    Heavy,
    /// Only a static import is rewritten to a yield instruction by OTP.
    YieldInstruction,
}

pub(crate) fn original_saved_call_dispatch(
    module: &str,
    function: &str,
    arity: u32,
    native_impl: &str,
) -> SavedCallDispatch {
    // A user-authored Rust callback does not acquire OTP builtin policy merely
    // by resolving through a process-aware registration pole.
    if !native_impl.starts_with("dreamvm-bif-") || !crate::is_canonical_bif(module, function, arity)
    {
        return SavedCallDispatch::Unclassified;
    }
    // Cross-crate canonical rows use the same original light-BIF boundary.
    // Native shortcuts for ordinary BEAM wrappers do not acquire that policy.
    // OTP 29.0.5 erts/emulator/beam/bif.tab marks exactly these as hbif.
    // ops.tab rewrites only static erlang:yield/0 imports to i_yield.
    match (module, function, arity) {
        ("erlang", "erase", 1)
        | ("erts_internal", "garbage_collect", 1)
        | ("erlang", "process_info", 1 | 2)
        | ("erlang", "put", 2)
        | ("erts_internal", "check_process_code", 1)
        | ("erlang", "hibernate", 3) => SavedCallDispatch::Heavy,
        ("erlang", "yield", 0) => SavedCallDispatch::YieldInstruction,
        _ => SavedCallDispatch::Ordinary,
    }
}

/// Selected small integer operation proved by one immutable stateless BIF row.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectedSmallArithmeticOperator {
    /// The canonical `erlang:'+'/2` provider.
    Add,
    /// The canonical `erlang:'-'/2` provider.
    Subtract,
    /// The canonical `erlang:'*'/2` provider.
    Multiply,
    /// The canonical `erlang:div/2` provider.
    Divide,
    /// The canonical `erlang:rem/2` provider.
    Remainder,
    /// The canonical `erlang:band/2` provider.
    BitAnd,
    /// The canonical `erlang:bor/2` provider.
    BitOr,
    /// The canonical `erlang:bxor/2` provider.
    BitXor,
}

impl SelectedSmallArithmeticOperator {
    const fn expected_cost(self) -> u32 {
        match self {
            Self::Add | Self::Subtract | Self::Multiply | Self::Divide | Self::Remainder => 2,
            Self::BitAnd | Self::BitOr | Self::BitXor => 1,
        }
    }
}

/// Selected unary numeric operation proved by one immutable stateless BIF row.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectedUnaryNumericOperator {
    /// The canonical `erlang:'+'/1` provider.
    UnaryPlus,
    /// The canonical `erlang:'-'/1` provider.
    Negate,
    /// The canonical `erlang:bnot/1` provider.
    BitNot,
    /// The canonical `erlang:abs/1` provider.
    Abs,
    /// The canonical `erlang:trunc/1` provider.
    Trunc,
    /// The canonical `erlang:round/1` provider.
    Round,
    /// The canonical `erlang:floor/1` provider.
    Floor,
    /// The canonical `erlang:ceil/1` provider.
    Ceil,
    /// The canonical `erlang:float/1` provider.
    Float,
    /// The canonical `erlang:byte_size/1` provider.
    ByteSize,
    /// The canonical `erlang:bit_size/1` provider.
    BitSize,
    /// The canonical `erlang:tuple_size/1` provider.
    TupleSize,
    /// The canonical `erlang:length/1` provider.
    Length,
}

impl SelectedUnaryNumericOperator {
    const fn expected_cost(self) -> u32 {
        match self {
            Self::Length => 0,
            Self::UnaryPlus
            | Self::BitNot
            | Self::Abs
            | Self::Float
            | Self::ByteSize
            | Self::BitSize
            | Self::TupleSize => 1,
            Self::Negate | Self::Trunc | Self::Round | Self::Floor | Self::Ceil => 2,
        }
    }
}

/// Selected stateless BIF proved by one immutable inventory row for bounded
/// in-slot interpreter fast paths.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectedInlineStatelessBif {
    /// `erlang:length/1` (`cost = 0`, continuation charges `len / 16`).
    Length1,
    /// `lists:reverse/2` (`cost = 1`, `<= 39` cells synchronous with 0 extra reductions).
    ListsReverse2,
    /// `lists:member/2` (`cost = 1`, continuation charges `visited_cells.div_ceil(16)`).
    ListsMember2,
    /// `erlang:phash2/1` (`cost = 0`, `< 128` work synchronous with 0 extra reductions).
    Phash2Arity1,
    /// `erlang:phash2/2` (`cost = 0`, `< 128` work synchronous with 0 extra reductions).
    Phash2Arity2,
    /// `erlang:phash/2` (`cost = 0`, `< 128` work synchronous with 0 extra reductions).
    PhashArity2,
    /// `erlang:binary_part/2` or `binary:part/2` (`cost = 1`, `owns_call_entry = true`).
    BinaryPart2,
    /// `erlang:binary_part/3` or `binary:part/3` (`cost = 1`, `owns_call_entry = true`).
    BinaryPart3,
    /// `erlang:atom_to_list/1` (`cost = 1`, `owns_call_entry = true`).
    AtomToList1,
    /// `erlang:setelement/3` (`cost = 1`, `owns_call_entry = true`).
    Setelement3,
}

/// Bitwise shift operator proved by one immutable `erlang` inventory row for
/// bounded `packed.rs` execution. Kept separate from
/// [`SelectedSmallArithmeticOperator`] so Cranelift's ABI stays unchanged.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectedPackedShiftOperator {
    /// `erlang:bsl/2`.
    ShiftLeft,
    /// `erlang:bsr/2`.
    ShiftRight,
}

/// Value-producing `Bif1` / `GcBif1` / `Bif2` / `GcBif2` provider proved by
/// one immutable `erlang` inventory row for in-scope `packed.rs` execution.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectedPackedInlineBif {
    /// `erlang:not/1`.
    Not1,
    /// `erlang:tuple_size/1`.
    TupleSize1,
    /// `erlang:byte_size/1`.
    ByteSize1,
    /// `erlang:bit_size/1`.
    BitSize1,
    /// `erlang:map_size/1`.
    MapSize1,
    /// `erlang:hd/1`.
    Hd1,
    /// `erlang:tl/1`.
    Tl1,
    /// `erlang:get/1`.
    Get1,
    /// `erlang:length/1`.
    Length1,
    /// `erlang:'=:='/2`.
    EqExact2,
    /// `erlang:'=/='/2`.
    NeExact2,
    /// `erlang:'=='/2`.
    Eq2,
    /// `erlang:'/='/2`.
    Ne2,
    /// `erlang:'<'/2`.
    Lt2,
    /// `erlang:'=<'/2`.
    Le2,
    /// `erlang:'>'/2`.
    Gt2,
    /// `erlang:'>='/2`.
    Ge2,
    /// `erlang:'and'/2`.
    And2,
    /// `erlang:'or'/2`.
    Or2,
    /// `erlang:'xor'/2`.
    Xor2,
    /// `erlang:element/2`.
    Element2,
    /// `erlang:is_map_key/2`.
    IsMapKey2,
    /// `erlang:map_get/2`.
    MapGet2,
}

/// Combined single-lookup classification for packed 1-arity BIF dispatch.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectedPackedBif1Kind {
    Inline(SelectedPackedInlineBif),
    Unary(SelectedUnaryNumericOperator),
}

/// Combined single-lookup classification for packed 2-arity BIF dispatch.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectedPackedBif2Kind {
    SmallArithmetic(SelectedSmallArithmeticOperator),
    Shift(SelectedPackedShiftOperator),
    Inline(SelectedPackedInlineBif),
}

/// Immutable call classifications shared by stateless and process BIF rows.
#[derive(Clone, Copy)]
pub(super) struct BifCallFacts {
    pub(super) saved_call_dispatch: SavedCallDispatch,
    pub(super) owns_call_entry: bool,
}

impl BifCallFacts {
    pub(super) fn new(
        module: &str,
        function: &str,
        arity: u32,
        native_impl: &str,
        cost_model: dreamvm_bif_traits::BifCostModel,
    ) -> Self {
        let saved_call_dispatch =
            original_saved_call_dispatch(module, function, arity, native_impl);
        Self {
            saved_call_dispatch,
            owns_call_entry: saved_call_dispatch == SavedCallDispatch::Ordinary
                && cost_model.constant() == Some(1),
        }
    }
}

/// Immutable classifications derived once from one resolved stateless row.
#[derive(Clone, Copy)]
struct BifRowFacts {
    call: BifCallFacts,
    small_arithmetic_operator: Option<SelectedSmallArithmeticOperator>,
    packed_shift_operator: Option<SelectedPackedShiftOperator>,
    packed_inline_bif: Option<SelectedPackedInlineBif>,
    unary_numeric_operator: Option<SelectedUnaryNumericOperator>,
    packed_bif1_kind: Option<SelectedPackedBif1Kind>,
    packed_bif2_kind: Option<SelectedPackedBif2Kind>,
    inline_stateless_bif: Option<SelectedInlineStatelessBif>,
    argument_forwarding: bool,
    counters_add: bool,
}

impl BifRowFacts {
    fn new(
        entry: &BifRegistration,
        cost_provenance: ResolvedBifCostProvenance,
        is_inventory: bool,
    ) -> Self {
        let call = BifCallFacts::new(
            entry.module,
            entry.function,
            entry.arity,
            entry.native_impl,
            entry.cost_model,
        );
        let small_arithmetic_operator = selected_small_arithmetic_operator(entry, cost_provenance);
        let packed_shift_operator =
            selected_packed_shift_operator(entry, cost_provenance, is_inventory);
        let packed_inline_bif = selected_packed_inline_bif(entry, cost_provenance, is_inventory);
        let unary_numeric_operator = selected_unary_numeric_operator(entry, cost_provenance);
        let packed_bif1_kind = (entry.arity == 1)
            .then(|| {
                packed_inline_bif
                    .map(SelectedPackedBif1Kind::Inline)
                    .or_else(|| unary_numeric_operator.map(SelectedPackedBif1Kind::Unary))
            })
            .flatten();
        let packed_bif2_kind = (entry.arity == 2)
            .then(|| {
                small_arithmetic_operator
                    .map(SelectedPackedBif2Kind::SmallArithmetic)
                    .or_else(|| packed_shift_operator.map(SelectedPackedBif2Kind::Shift))
                    .or_else(|| packed_inline_bif.map(SelectedPackedBif2Kind::Inline))
            })
            .flatten();
        let inline_stateless_bif =
            selected_inline_stateless_bif(entry, cost_provenance, is_inventory);
        let callback: dreamvm_bif_traits::BifFn = crate::stdlib::bif_append_op_selected_shim;
        let counters_add_callback: dreamvm_bif_traits::BifFn =
            crate::counters::bif_counters_add_selected_shim;
        Self {
            call,
            small_arithmetic_operator,
            packed_shift_operator,
            packed_inline_bif,
            unary_numeric_operator,
            packed_bif1_kind,
            packed_bif2_kind,
            inline_stateless_bif,
            argument_forwarding: entry.module == "erlang"
                && entry.function == "++"
                && entry.arity == 2
                && std::ptr::fn_addr_eq(entry.func, callback),
            counters_add: entry.module == "counters"
                && entry.function == "add"
                && entry.arity == 3
                && std::ptr::fn_addr_eq(entry.func, counters_add_callback),
        }
    }
}

fn selected_packed_shift_operator(
    entry: &BifRegistration,
    cost_provenance: ResolvedBifCostProvenance,
    is_inventory: bool,
) -> Option<SelectedPackedShiftOperator> {
    if !is_inventory
        || entry.module != "erlang"
        || entry.arity != 2
        || cost_provenance != ResolvedBifCostProvenance::SourceExplicit
        || entry.cost_model.constant() != Some(1)
    {
        return None;
    }
    let (op, callback): (SelectedPackedShiftOperator, dreamvm_bif_traits::BifFn) =
        match entry.function {
            "bsl" => (
                SelectedPackedShiftOperator::ShiftLeft,
                crate::bitwise::bif_bsl_selected_shim,
            ),
            "bsr" => (
                SelectedPackedShiftOperator::ShiftRight,
                crate::bitwise::bif_bsr_selected_shim,
            ),
            _ => return None,
        };
    std::ptr::fn_addr_eq(entry.func, callback).then_some(op)
}

fn selected_packed_inline_bif(
    entry: &BifRegistration,
    cost_provenance: ResolvedBifCostProvenance,
    is_inventory: bool,
) -> Option<SelectedPackedInlineBif> {
    if !is_inventory
        || entry.module != "erlang"
        || cost_provenance != ResolvedBifCostProvenance::SourceExplicit
    {
        return None;
    }
    let (candidate, expected_cost, callback): (
        SelectedPackedInlineBif,
        u32,
        dreamvm_bif_traits::BifFn,
    ) = match (entry.function, entry.arity) {
        ("not", 1) => (
            SelectedPackedInlineBif::Not1,
            1,
            crate::stdlib::bif_not_selected_shim,
        ),
        ("tuple_size", 1) => (
            SelectedPackedInlineBif::TupleSize1,
            1,
            crate::stdlib::bif_tuple_size_selected_shim,
        ),
        ("byte_size", 1) => (
            SelectedPackedInlineBif::ByteSize1,
            1,
            crate::stdlib::bif_byte_size_selected_shim,
        ),
        ("bit_size", 1) => (
            SelectedPackedInlineBif::BitSize1,
            1,
            crate::stdlib::bif_bit_size_selected_shim,
        ),
        ("map_size", 1) => (
            SelectedPackedInlineBif::MapSize1,
            1,
            crate::stdlib::bif_map_size_selected_shim,
        ),
        ("hd", 1) => (
            SelectedPackedInlineBif::Hd1,
            1,
            crate::stdlib::bif_hd_selected_shim,
        ),
        ("tl", 1) => (
            SelectedPackedInlineBif::Tl1,
            1,
            crate::stdlib::bif_tl_selected_shim,
        ),
        ("get", 1) => (
            SelectedPackedInlineBif::Get1,
            0,
            crate::stdlib::bif_get_1_selected_shim,
        ),
        ("length", 1) => (
            SelectedPackedInlineBif::Length1,
            0,
            crate::stdlib::bif_length_selected_shim,
        ),
        ("=:=", 2) => (
            SelectedPackedInlineBif::EqExact2,
            1,
            crate::cmp::bif_exact_eq_selected_shim,
        ),
        ("=/=", 2) => (
            SelectedPackedInlineBif::NeExact2,
            1,
            crate::cmp::bif_exact_ne_selected_shim,
        ),
        ("==", 2) => (
            SelectedPackedInlineBif::Eq2,
            1,
            crate::cmp::bif_eq_selected_shim,
        ),
        ("/=", 2) => (
            SelectedPackedInlineBif::Ne2,
            1,
            crate::cmp::bif_ne_selected_shim,
        ),
        ("<", 2) => (
            SelectedPackedInlineBif::Lt2,
            1,
            crate::cmp::bif_lt_selected_shim,
        ),
        ("=<", 2) => (
            SelectedPackedInlineBif::Le2,
            1,
            crate::cmp::bif_lte_selected_shim,
        ),
        (">", 2) => (
            SelectedPackedInlineBif::Gt2,
            1,
            crate::cmp::bif_gt_selected_shim,
        ),
        (">=", 2) => (
            SelectedPackedInlineBif::Ge2,
            1,
            crate::cmp::bif_gte_selected_shim,
        ),
        ("and", 2) => (
            SelectedPackedInlineBif::And2,
            1,
            crate::stdlib::bif_and_selected_shim,
        ),
        ("or", 2) => (
            SelectedPackedInlineBif::Or2,
            1,
            crate::stdlib::bif_or_selected_shim,
        ),
        ("xor", 2) => (
            SelectedPackedInlineBif::Xor2,
            1,
            crate::stdlib::bif_xor_selected_shim,
        ),
        ("element", 2) => (
            SelectedPackedInlineBif::Element2,
            1,
            crate::stdlib::bif_element_selected_shim,
        ),
        ("is_map_key", 2) => (
            SelectedPackedInlineBif::IsMapKey2,
            1,
            crate::stdlib::bif_is_map_key_selected_shim,
        ),
        ("map_get", 2) => (
            SelectedPackedInlineBif::MapGet2,
            1,
            crate::stdlib::bif_map_get_selected_shim,
        ),
        _ => return None,
    };
    (entry.cost_model.constant() == Some(expected_cost)
        && std::ptr::fn_addr_eq(entry.func, callback))
    .then_some(candidate)
}

fn selected_inline_stateless_bif(
    entry: &BifRegistration,
    cost_provenance: ResolvedBifCostProvenance,
    is_inventory: bool,
) -> Option<SelectedInlineStatelessBif> {
    if !is_inventory || cost_provenance != ResolvedBifCostProvenance::SourceExplicit {
        return None;
    }
    if entry.module == "lists"
        && entry.arity == 2
        && entry.native_impl == "dreamvm-bif-lists"
        && entry.visibility == BifVisibility::Public
        && entry.cost_model.constant() == Some(1)
    {
        return match entry.function {
            "reverse" => Some(SelectedInlineStatelessBif::ListsReverse2),
            "member" => Some(SelectedInlineStatelessBif::ListsMember2),
            _ => None,
        };
    }
    let (candidate, expected_cost, callback): (
        SelectedInlineStatelessBif,
        u32,
        dreamvm_bif_traits::BifFn,
    ) = match (entry.module, entry.function, entry.arity) {
        ("erlang", "length", 1) => (
            SelectedInlineStatelessBif::Length1,
            0,
            crate::stdlib::bif_length_selected_shim,
        ),
        ("erlang", "phash2", 1) => (
            SelectedInlineStatelessBif::Phash2Arity1,
            0,
            crate::phash2::bif_phash2_1_selected_shim,
        ),
        ("erlang", "phash2", 2) => (
            SelectedInlineStatelessBif::Phash2Arity2,
            0,
            crate::phash2::bif_phash2_2_selected_shim,
        ),
        ("erlang", "phash", 2) => (
            SelectedInlineStatelessBif::PhashArity2,
            0,
            crate::phash2::bif_phash_2_selected_shim,
        ),
        ("erlang", "binary_part", 2) => (
            SelectedInlineStatelessBif::BinaryPart2,
            1,
            crate::stdlib::bif_binary_part_2_selected_shim,
        ),
        ("binary", "part", 2) => (
            SelectedInlineStatelessBif::BinaryPart2,
            1,
            crate::binary_mod::bif_binary_part_mod_2_selected_shim,
        ),
        ("erlang", "binary_part", 3) => (
            SelectedInlineStatelessBif::BinaryPart3,
            1,
            crate::stdlib::bif_binary_part_3_selected_shim,
        ),
        ("binary", "part", 3) => (
            SelectedInlineStatelessBif::BinaryPart3,
            1,
            crate::binary_mod::bif_binary_part_mod_3_selected_shim,
        ),
        ("erlang", "atom_to_list", 1) => (
            SelectedInlineStatelessBif::AtomToList1,
            1,
            crate::stdlib::bif_atom_to_list_selected_shim,
        ),
        ("erlang", "setelement", 3) => (
            SelectedInlineStatelessBif::Setelement3,
            1,
            crate::stdlib::bif_setelement_selected_shim,
        ),
        _ => return None,
    };
    (entry.cost_model.constant() == Some(expected_cost)
        && std::ptr::fn_addr_eq(entry.func, callback))
    .then_some(candidate)
}

fn selected_unary_numeric_operator(
    entry: &BifRegistration,
    cost_provenance: ResolvedBifCostProvenance,
) -> Option<SelectedUnaryNumericOperator> {
    if entry.module != "erlang"
        || entry.arity != 1
        || cost_provenance != ResolvedBifCostProvenance::SourceExplicit
    {
        return None;
    }
    let (operator, callback): (SelectedUnaryNumericOperator, dreamvm_bif_traits::BifFn) =
        match entry.function {
            "+" => (
                SelectedUnaryNumericOperator::UnaryPlus,
                crate::arith::bif_unary_plus_selected_shim,
            ),
            "-" => (
                SelectedUnaryNumericOperator::Negate,
                crate::arith::bif_neg_selected_shim,
            ),
            "bnot" => (
                SelectedUnaryNumericOperator::BitNot,
                crate::bitwise::bif_bnot_selected_shim,
            ),
            "abs" => (
                SelectedUnaryNumericOperator::Abs,
                crate::arith::bif_abs_selected_shim,
            ),
            "trunc" => (
                SelectedUnaryNumericOperator::Trunc,
                crate::arith::bif_trunc_selected_shim,
            ),
            "round" => (
                SelectedUnaryNumericOperator::Round,
                crate::arith::bif_round_selected_shim,
            ),
            "floor" => (
                SelectedUnaryNumericOperator::Floor,
                crate::arith::bif_floor_selected_shim,
            ),
            "ceil" => (
                SelectedUnaryNumericOperator::Ceil,
                crate::arith::bif_ceil_selected_shim,
            ),
            "float" => (
                SelectedUnaryNumericOperator::Float,
                crate::arith::bif_float_selected_shim,
            ),
            "byte_size" => (
                SelectedUnaryNumericOperator::ByteSize,
                crate::stdlib::bif_byte_size_selected_shim,
            ),
            "bit_size" => (
                SelectedUnaryNumericOperator::BitSize,
                crate::stdlib::bif_bit_size_selected_shim,
            ),
            "tuple_size" => (
                SelectedUnaryNumericOperator::TupleSize,
                crate::stdlib::bif_tuple_size_selected_shim,
            ),
            "length" => (
                SelectedUnaryNumericOperator::Length,
                crate::stdlib::bif_length_selected_shim,
            ),
            _ => return None,
        };
    (entry.cost_model.constant() == Some(operator.expected_cost())
        && std::ptr::fn_addr_eq(entry.func, callback))
    .then_some(operator)
}

fn selected_small_arithmetic_operator(
    entry: &BifRegistration,
    cost_provenance: ResolvedBifCostProvenance,
) -> Option<SelectedSmallArithmeticOperator> {
    if entry.module != "erlang"
        || entry.arity != 2
        || cost_provenance != ResolvedBifCostProvenance::SourceExplicit
    {
        return None;
    }
    let (operator, callback): (SelectedSmallArithmeticOperator, dreamvm_bif_traits::BifFn) =
        match entry.function {
            "+" => (
                SelectedSmallArithmeticOperator::Add,
                crate::arith::bif_add_selected_shim,
            ),
            "-" => (
                SelectedSmallArithmeticOperator::Subtract,
                crate::arith::bif_sub_selected_shim,
            ),
            "*" => (
                SelectedSmallArithmeticOperator::Multiply,
                crate::arith::bif_mul_selected_shim,
            ),
            "div" => (
                SelectedSmallArithmeticOperator::Divide,
                crate::arith::bif_div_selected_shim,
            ),
            "rem" => (
                SelectedSmallArithmeticOperator::Remainder,
                crate::arith::bif_rem_selected_shim,
            ),
            "band" => (
                SelectedSmallArithmeticOperator::BitAnd,
                crate::bitwise::bif_band_selected_shim,
            ),
            "bor" => (
                SelectedSmallArithmeticOperator::BitOr,
                crate::bitwise::bif_bor_selected_shim,
            ),
            "bxor" => (
                SelectedSmallArithmeticOperator::BitXor,
                crate::bitwise::bif_bxor_selected_shim,
            ),
            _ => return None,
        };
    (entry.cost_model.constant() == Some(operator.expected_cost())
        && std::ptr::fn_addr_eq(entry.func, callback))
    .then_some(operator)
}

#[derive(Clone, Copy)]
struct ProcessBifSymbol {
    module: &'static str,
    function: &'static str,
    arity: u32,
    saved_call_dispatch: SavedCallDispatch,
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
    /// Pure classifications in `BifRef` order across `entries` then `ext`.
    /// They are derived from each resolved row once, at registration time.
    row_facts: Vec<BifRowFacts>,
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
    /// Not consulted by [`BifTable::lookup`]. Canonical MFA resolution uses
    /// it during lowering and qualified local-call dispatch. Borrowed name
    /// probes allocate nothing. Indices are in the sentinel range starting
    /// at [`PROCESS_BIF_SENTINEL_BASE`].
    process_resolver: MfaIndex,
    /// Local NIF-stub visibility index over the same complete process slots.
    process_nif_resolver: HashMap<(&'static str, &'static str, u32), BifRef>,
    /// Canonical inverse of the complete process slots, indexed by sentinel offset.
    ///
    /// Artifact symbolization must not search the hash map: iteration order is
    /// deliberately unspecified. This vector is populated by the same ordered
    /// registry walk that assigns sentinel offsets, so one handle has exactly
    /// one canonical MFA or no symbol at all.
    process_symbols: Vec<ProcessBifSymbol>,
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

    /// Native BIFs whose unchanged BEAM wrapper must commit before dispatch.
    ///
    /// This is populated once, after the canonical table has received every
    /// extension, from the validated NIF-interception registry. Dispatch reads
    /// it by [`BifRef`]; it never probes the code path to infer policy from a
    /// file that happens to be present.
    wrapper_required_bifs: Vec<u8>,

    /// Cached identity for the exact dense dispatch table consumed by native
    /// products. Mutations that change hashed table identity reset this cache.
    abi_fingerprint: OnceLock<Result<BifAbiFingerprint, BifAbiFingerprintError>>,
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
        let mut row_facts = Vec::with_capacity(raw.len());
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
            row_facts.push(BifRowFacts::new(
                &entries[entries.len() - 1],
                resolved_provenance,
                true,
            ));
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

        Self {
            by_mfa,
            nif_by_mfa,
            entries,
            entry_cost_provenance,
            row_facts,
            ext: Vec::new(),
            ext_cost_provenance: Vec::new(),
            cost_overlay,
            enabled_capabilities,
            process_resolver: HashMap::default(),
            process_nif_resolver: HashMap::default(),
            process_symbols: Vec::new(),
            pdict_bifs,

            wrapper_required_bifs: Vec::new(),
            abi_fingerprint: OnceLock::new(),
        }
    }

    /// Mark every currently registered BIF in `module` as wrapper-required.
    ///
    /// Call this only after all [`Self::extend_entries`] operations. The canonical
    /// builder applies the modules from the validated NIF-interception
    /// registry as its final table-construction step. Keeping the policy on
    /// `BifRef` makes dispatch a single indexed byte read rather than an MFA
    /// lookup or code-path scan.
    pub fn require_wrapper_module(&mut self, module: &str) {
        self.invalidate_abi_fingerprint();
        self.wrapper_required_bifs
            .resize(self.entries.len() + self.ext.len(), 0);
        let Some(functions) = self.by_mfa.get(module) else {
            return;
        };
        let wrapper_required_bifs = &mut self.wrapper_required_bifs;
        for arities in functions.values() {
            for &bif in arities.values() {
                wrapper_required_bifs[bif.index() as usize] = 1;
            }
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
        self.invalidate_abi_fingerprint();
        self.wrapper_required_bifs
            .resize(self.entries.len() + self.ext.len(), 0);
        let entries = &self.entries;
        let ext = &self.ext;
        let wrapper_required_bifs = &mut self.wrapper_required_bifs;
        let Some(functions) = self.by_mfa.get(module) else {
            return;
        };
        for arities in functions.values() {
            for &bif in arities.values() {
                let index = bif.index() as usize;
                let entry = if index < entries.len() {
                    entries.get(index)
                } else {
                    ext.get(index - entries.len())
                };
                let Some(entry) = entry else {
                    continue;
                };
                if entry.native_impl == native_impl
                    && entry.cost_metadata.authoring_surface == NativeAuthoringSurface::Rustler
                {
                    wrapper_required_bifs[index] = 1;
                }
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

    /// Inspect the original registered row, never a shared function address.
    ///
    /// This private runtime contract selects original call-entry debits and
    /// saved-call dispatch. A yield export remains ordinary at dynamic sites.
    #[doc(hidden)]
    pub fn saved_call_dispatch(&self, bif: BifRef) -> Option<SavedCallDispatch> {
        if self.entry_view(bif).is_some() {
            return self
                .row_facts
                .get(bif.index() as usize)
                .map(|facts| facts.call.saved_call_dispatch);
        }
        let offset = bif.index().checked_sub(PROCESS_BIF_SENTINEL_BASE)? as usize;
        let symbol = self.process_symbols.get(offset)?;
        let entry = crate::process::PROCESS_BIF_REGISTRY.get(offset)?;
        if symbol.module != entry.module
            || symbol.function != entry.function
            || symbol.arity != entry.arity
        {
            return None;
        }
        Some(symbol.saved_call_dispatch)
    }

    /// Exclude the fixed-one entry baseline of an ordinary canonical BIF.
    ///
    /// The authored call instruction owns that entry. Continuation/body work
    /// is charged separately, and custom providers retain their full declared
    /// cost. Higher and dynamic declarations retain their full work charge.
    /// Call sites that already debit this entry use the same policy,
    /// including fixed BIF and GC-BIF instructions.
    #[doc(hidden)]
    pub fn external_call_body_cost(&self, bif: BifRef, declared: u32) -> u32 {
        if self
            .row_facts
            .get(bif.index() as usize)
            .is_some_and(|facts| facts.call.owns_call_entry)
        {
            declared.saturating_sub(1)
        } else {
            declared
        }
    }

    /// Return `true` if `bif` may return a
    /// [`TrapFuture`](dreamvm_bif_traits::NativeOutcome::TrapFuture), parking
    /// the calling process until asynchronous work completes.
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
    /// Panics if any `entry` requests dirty scheduling. Stateless rows require
    /// normal scheduling; dirty native calls use their process-owned provider.
    pub fn extend_entries(&mut self, entries: impl IntoIterator<Item = BifRegistration>) {
        for mut entry in entries {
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
            self.invalidate_abi_fingerprint();
            self.row_facts
                .push(BifRowFacts::new(&entry, resolved_provenance, false));
            self.ext.push(entry);
            self.ext_cost_provenance.push(resolved_provenance);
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
    /// Panics if any `entry` requests dirty scheduling (same precondition as
    /// [`extend_entries`](Self::extend_entries)), or if any
    /// entry's `(module, function, arity)` is already present in `by_mfa`.
    #[cfg(test)]
    pub fn extend_strict(&mut self, entries: impl IntoIterator<Item = BifRegistration>) {
        for mut entry in entries {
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
            self.invalidate_abi_fingerprint();
            self.row_facts
                .push(BifRowFacts::new(&entry, resolved_provenance, false));
            self.ext.push(entry);
            self.ext_cost_provenance.push(resolved_provenance);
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
        mfa_index_get(&self.process_resolver, module, function, arity)
    }

    /// Observe whether this table can resolve any public local native entry.
    #[doc(hidden)]
    #[inline]
    #[must_use]
    pub fn has_local_native_module(&self, module: &str) -> bool {
        self.by_mfa.contains_key(module) || self.process_resolver.contains_key(module)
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
    #[inline]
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
    /// Every selected cookie, counters, atomics, and trace-session destruction
    /// row charges and executes once. A term-building row retains a rootless
    /// build plan, invalid arguments retain a value-free exception, and
    /// fixed-atom mutations use the separately prepared word.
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
                || (entry.module == "prim_socket"
                    && matches!(
                        (entry.function, entry.arity),
                        ("nif_setopt", 5)
                            | ("nif_open", 2 | 4)
                            | ("nif_accept", 2)
                            | ("nif_close", 1)
                            | ("nif_peeloff", 2)
                    ))
                || (entry.module == "erts_internal"
                    && entry.function == "trace_session_destroy"
                    && entry.arity == 1)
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

    /// Socket lifecycle rows whose accepted resource mutation cannot replay.
    #[doc(hidden)]
    pub fn selected_socket_registry_bif(&self, bif: BifRef) -> bool {
        self.entry_view(bif).is_some_and(|entry| {
            entry.module == "prim_socket"
                && matches!(
                    (entry.function, entry.arity),
                    ("nif_setopt", 5)
                        | ("nif_open", 2 | 4)
                        | ("nif_accept", 2)
                        | ("nif_close", 1)
                        | ("nif_peeloff", 2)
                )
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

    /// Return the fitting-Small opcode provider proved by this exact row.
    ///
    /// Only the original arithmetic callbacks qualify. This does not admit an
    /// operand or apply to external calls.
    #[doc(hidden)]
    #[inline]
    #[must_use]
    pub fn selected_small_arithmetic_operator(
        &self,
        bif: BifRef,
    ) -> Option<SelectedSmallArithmeticOperator> {
        self.row_facts
            .get(bif.index() as usize)?
            .small_arithmetic_operator
    }

    #[doc(hidden)]
    #[inline]
    #[must_use]
    pub fn selected_packed_shift_operator(
        &self,
        bif: BifRef,
    ) -> Option<SelectedPackedShiftOperator> {
        self.row_facts
            .get(bif.index() as usize)?
            .packed_shift_operator
    }

    #[doc(hidden)]
    #[inline(always)]
    #[must_use]
    pub fn selected_packed_inline_bif(&self, bif: BifRef) -> Option<SelectedPackedInlineBif> {
        self.row_facts.get(bif.index() as usize)?.packed_inline_bif
    }

    #[doc(hidden)]
    #[inline(always)]
    #[must_use]
    pub fn selected_packed_bif1_kind(&self, bif: BifRef) -> Option<SelectedPackedBif1Kind> {
        self.row_facts.get(bif.index() as usize)?.packed_bif1_kind
    }

    #[doc(hidden)]
    #[inline(always)]
    #[must_use]
    pub fn selected_packed_bif2_kind(&self, bif: BifRef) -> Option<SelectedPackedBif2Kind> {
        self.row_facts.get(bif.index() as usize)?.packed_bif2_kind
    }

    #[doc(hidden)]
    #[must_use]
    pub fn selected_unary_numeric_operator(
        &self,
        bif: BifRef,
    ) -> Option<SelectedUnaryNumericOperator> {
        self.row_facts
            .get(bif.index() as usize)?
            .unary_numeric_operator
    }

    #[doc(hidden)]
    #[must_use]
    pub fn selected_inline_stateless_bif(&self, bif: BifRef) -> Option<SelectedInlineStatelessBif> {
        self.row_facts
            .get(bif.index() as usize)?
            .inline_stateless_bif
    }

    /// Check the source-selected `counters:add/3` implementation without
    /// exposing its callback address to downstream crates.
    ///
    /// The caller remains responsible for validating the row's cost and
    /// visibility metadata. This predicate only proves that the resolved row
    /// still points at DREAM's selected callback.
    #[doc(hidden)]
    #[must_use]
    pub fn is_selected_counters_add(&self, bif: BifRef) -> bool {
        self.row_facts
            .get(bif.index() as usize)
            .is_some_and(|facts| facts.counters_add)
    }

    /// Record one selected `counters` cost evaluation when test observability is
    /// enabled.
    #[doc(hidden)]
    #[inline]
    pub fn record_selected_counters_cost(&self, bif: BifRef) {
        #[cfg(feature = "test-observability")]
        if let Ok(entry) = self.selected_entry(bif) {
            crate::counters::record_selected_counters_cost(
                entry.module,
                entry.function,
                entry.arity,
            );
        }
        #[cfg(not(feature = "test-observability"))]
        let _ = bif;
    }

    /// Qualify the original regex provider before its BEAM global trap export.
    #[doc(hidden)]
    #[must_use]
    pub fn is_selected_regex_run(&self, bif: BifRef) -> bool {
        let Some(entry) = self.entry_view(bif) else {
            return false;
        };
        let callback: dreamvm_bif_traits::BifFn = match entry.arity {
            2 if entry.function == "run" => crate::re::bif_re_run_2_selected_shim,
            3 if entry.function == "run" => crate::re::bif_re_run_3_selected_shim,
            4 if entry.function == "internal_run" => crate::re::bif_re_internal_run_4_selected_shim,
            _ => return false,
        };
        entry.module == "re" && std::ptr::fn_addr_eq(entry.func, callback)
    }

    /// Identify the canonical bounded argument-forwarding provider.
    #[doc(hidden)]
    #[must_use]
    pub fn is_selected_argument_forwarding(&self, bif: BifRef) -> bool {
        self.row_facts
            .get(bif.index() as usize)
            .is_some_and(|facts| facts.argument_forwarding)
    }

    /// Audit a source-selected pure return of one original argument.
    /// The ordinary BIF and this caller share the same bounded shape probe.
    #[doc(hidden)]
    pub fn probe_argument_forwarding(
        &self,
        bif: BifRef,
        args: BifArgs<'_>,
    ) -> Option<(usize, u32)> {
        if !self.is_selected_argument_forwarding(bif) {
            return None;
        }
        let argument = crate::stdlib::append_identity_argument(args)?;
        let cost = self.reduction_cost(bif, args).ok()?;
        Some((argument, cost))
    }

    /// Replace the canonical append row's cost callback for a focused runtime
    /// control and rebuild its derived row facts and cached inventory identity.
    ///
    /// # Panics
    ///
    /// Panics if the canonical append row is missing or the table inventory is
    /// not dense.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_use_argument_dependent_append_cost(&mut self) -> BifAbiFingerprint {
        let bif = self
            .lookup("erlang", "++", 2)
            .expect("canonical append registration is present");
        let index = bif.index() as usize;
        assert!(
            self.row_facts
                .get(index)
                .is_some_and(|facts| facts.argument_forwarding),
            "test cost applies only to the canonical append provider"
        );
        let provenance = *self
            .entry_cost_provenance
            .get(index)
            .expect("canonical append is an inventory row");
        let facts = {
            let entry = self
                .entries
                .get_mut(index)
                .expect("canonical append is an inventory row");
            entry.cost_model = BifCostModel::NativeCallback {
                callback: argument_dependent_append_test_cost,
                expression: "test-left-nil-cost",
            };
            BifRowFacts::new(entry, provenance, true)
        };
        self.row_facts[index] = facts;
        self.invalidate_abi_fingerprint();
        self.abi_fingerprint()
            .expect("the canonical BIF table remains dense")
    }

    /// Take and clear the current thread's test append-cost callback count.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_take_argument_dependent_append_cost_evaluations() -> u64 {
        APPEND_TEST_COST_EVALUATIONS.with(|evaluations| evaluations.replace(0))
    }

    /// Evaluate one selected stateless reduction cost against the exact
    /// lexical operand cohort used by dispatch.
    ///
    /// # Errors
    ///
    /// Returns a typed boundary fault for a process sentinel, an invalid
    /// handle, or a panicking dynamic-cost callback.
    #[inline]
    pub fn reduction_cost(
        &self,
        bif: BifRef,
        args: BifArgs<'_>,
    ) -> Result<u32, StatelessDispatchFault> {
        let entry = self.selected_entry(bif)?;
        #[cfg(feature = "test-observability")]
        crate::counters::record_selected_counters_cost(entry.module, entry.function, entry.arity);
        if let Some(cost) = entry.cost_model.constant() {
            return Ok(cost);
        }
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
        *self
            .abi_fingerprint
            .get_or_init(|| self.compute_abi_fingerprint())
    }

    fn compute_abi_fingerprint(&self) -> Result<BifAbiFingerprint, BifAbiFingerprintError> {
        let mut hasher = Sha256::new();
        // Declaring Rust module paths (`BifRegistration::origin`) are not part of
        // the identity: a row's meaning is its BEAM MFA, owning package,
        // capability, visibility, lookup role, and trap/wrapper flags. Duplicate
        // registrations are rejected, so origin never distinguishes two rows, and
        // moving a BIF between Rust modules must not invalidate artifacts.
        hasher.update(b"DREAM_STATIC_BIF_ABI_V3");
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

    fn invalidate_abi_fingerprint(&mut self) {
        let _ = self.abi_fingerprint.take();
    }

    /// Populate the resolver-only index for process-context BIFs.
    ///
    /// After this call, [`BifTable::resolve_bif`] returns `Some(BifRef)` for
    /// every public process MFA admitted by the active provider. Local NIF
    /// resolution includes private rows from that same complete inventory.
    /// Both indexes use `PROCESS_BIF_REGISTRY` order. The returned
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

        let registrations = crate::process::PROCESS_BIF_REGISTRY
            .iter()
            .map(|e| (e.module, e.function, e.arity, e.visibility));
        for (offset, (module, function, arity, visibility)) in registrations.enumerate() {
            let key = (module, function, arity);
            let sentinel = BifRef::new(PROCESS_BIF_SENTINEL_BASE + offset as u32);
            assert!(
                !self.process_nif_resolver.contains_key(&key),
                "duplicate process BIF resolver entry for {module}:{function}/{arity}",
            );
            self.process_nif_resolver.insert(key, sentinel);
            if visibility == BifVisibility::Public {
                mfa_index_insert(
                    &mut self.process_resolver,
                    module,
                    function,
                    arity,
                    sentinel,
                );
            }
            let entry = crate::process::PROCESS_BIF_REGISTRY
                .get(offset)
                .expect("the process symbol walk follows its registration registry");
            self.process_symbols.push(ProcessBifSymbol {
                module,
                function,
                arity,
                saved_call_dispatch: original_saved_call_dispatch(
                    module,
                    function,
                    arity,
                    entry.native_impl,
                ),
            });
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
    pub cost_metadata: dreamvm_bif_traits::BifCostMetadata,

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
            .or_else(|| {
                self.process_nif_resolver
                    .get(&(module.as_str(), function.as_str(), arity))
                    .copied()
            })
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
        let symbol = self.process_symbols.get(offset as usize)?;
        Some(erly_symbols::Mfa::new(
            Atom::from_utf8(symbol.module.as_bytes()).ok()?,
            Atom::from_utf8(symbol.function.as_bytes()).ok()?,
            symbol.arity,
        ))
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod call_entry_baseline_tests {
    use super::*;

    /// Derived call facts equal their row definition for each inventory row,
    /// and a reference outside the table owns nothing.
    #[test]
    fn precomputed_call_entry_baseline_matches_its_definition() {
        let table = BifTable::new();
        let mut owning = 0;
        for index in 0..table.row_facts.len() {
            let bif = BifRef::new(index as u32);
            let view = table
                .entry_view(bif)
                .expect("every precomputed row has a view");
            let defined = table.saved_call_dispatch(bif) == Some(SavedCallDispatch::Ordinary)
                && view.cost_model.constant() == Some(1);
            assert_eq!(
                table.external_call_body_cost(bif, 7),
                if defined { 6 } else { 7 },
                "{}:{}/{}",
                view.module,
                view.function,
                view.arity
            );
            owning += usize::from(defined);
        }
        assert!(owning > 0, "some canonical light BIFs own their entry");
        assert_eq!(table.row_facts.len(), table.entries.len() + table.ext.len());
        assert_eq!(table.external_call_body_cost(BifRef::new(u32::MAX), 7), 7);
    }
}

#[cfg(test)]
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
            _pins: Vec<usize>,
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

    include!("tests/private_process_visibility_probe.rs");

    #[test]
    fn private_process_nif_resolves_only_the_local_process_slot() {
        let mut table = BifTable::new();
        table.extend_process_bif_resolver();
        let process = crate::process::ProcessBifTable::new();
        let module = Atom::known("private_process_visibility_probe");
        let function = Atom::known("run");
        assert!(table.resolve_bif(&module, &function, 0).is_none());
        assert!(table.resolve_static_bif(&module, &function, 0).is_none());
        assert!(
            table
                .resolve_process_bif_index(&module, &function, 0)
                .is_none()
        );
        assert!(
            process
                .lookup(module.as_str(), function.as_str(), 0)
                .is_none()
        );
        assert!(
            !process
                .iter_native_mfas()
                .any(|mfa| mfa == (module.as_str(), function.as_str(), 0))
        );
        assert!(!crate::process::is_builtin_atoms(&module, &function, 0));
        let nif = table
            .resolve_nif_intercept(&module, &function, 0)
            .expect("local NIF resolves");
        let slot = table
            .process_bif_index(nif)
            .expect("NIF names process sentinel");
        assert!(process.selected_index(slot).is_some());
        let entry = process
            .entry_view(slot)
            .expect("same complete process inventory order");
        assert_eq!(
            (entry.module, entry.function, entry.arity),
            (module.as_str(), function.as_str(), 0)
        );
        assert_eq!(entry.visibility, BifVisibility::PrivateNif);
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
            module: "selected_capability_probe",
            function: "run",
            arity: 0,
            cost_model: BifCostModel::Constant(1),
            func: raises_badarg,
            cost_metadata: dreamvm_bif_traits::BifCostMetadata::legacy(),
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
            cost_metadata: dreamvm_bif_traits::BifCostMetadata::legacy(),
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
        dirty.cost_metadata = dreamvm_bif_traits::BifCostMetadata::declared(
            dreamvm_bif_traits::DeclaredBifCostProvenance::Explicit,
            dreamvm_bif_traits::ReductionChargeOwner::DispatchDescriptor,
            dreamvm_bif_traits::BifSchedule::DirtyCpu,
            dreamvm_bif_traits::NativeAuthoringSurface::DreamBif,
            dreamvm_bif_traits::DeclaredBifCostKind::Literal,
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
        assert_eq!(
            disabled.selected_small_arithmetic_operator(plus),
            Some(SelectedSmallArithmeticOperator::Add)
        );
        let append = disabled.lookup("erlang", "++", 2).unwrap();
        assert!(disabled.is_selected_argument_forwarding(append));
        let connect = disabled
            .lookup("dreamvm_internal", "connect_node", 1)
            .unwrap();
        assert!(disabled.bif_may_trap(connect));
        assert!(!disabled.bif_may_trap(plus));

        let capability_ref = (0..disabled.inventory_len())
            .map(|index| BifRef::new(index as u32))
            .find(|bif| {
                let row = disabled.entry_view(*bif).expect("dense inventory row");
                row.module == "selected_capability_probe" && row.function == "run"
            })
            .expect("capability row keeps its dense slot while disabled");
        assert_eq!(
            disabled.saved_call_dispatch(capability_ref),
            Some(SavedCallDispatch::Unclassified)
        );
        assert_eq!(disabled.external_call_body_cost(capability_ref, 7), 7);

        let mut extension = BifTable::new();
        extension.extend_entries([registration(
            "row_fact_extension",
            raises_badarg,
            BifCostModel::Constant(1),
        )]);
        let extension_ref = extension
            .lookup("selected_dispatch_probe", "row_fact_extension", 0)
            .expect("extension row resolves");
        assert_eq!(
            extension.row_facts.len(),
            extension.entries.len() + extension.ext.len()
        );
        assert_eq!(
            extension.saved_call_dispatch(extension_ref),
            Some(SavedCallDispatch::Unclassified)
        );
        assert_eq!(extension.external_call_body_cost(extension_ref, 7), 7);
        assert_eq!(
            extension.selected_small_arithmetic_operator(extension_ref),
            None
        );
        assert!(!extension.is_selected_argument_forwarding(extension_ref));
    }

    #[test]
    fn moving_a_bif_to_another_rust_module_keeps_the_abi_fingerprint() {
        let fingerprint = |origin: &'static str| {
            let mut table = BifTable::new();
            let mut row = registration("moved", raises_badarg, BifCostModel::Constant(1));
            row.origin = origin;
            table.extend_entries([row]);
            table.abi_fingerprint().unwrap()
        };
        assert_eq!(
            fingerprint("dispatch::selected_tests"),
            fingerprint("dispatch::selected_tests::moved_module")
        );
    }

    #[test]
    fn selected_table_abi_cache_tracks_identity_mutations() {
        let mut table = BifTable::new();
        let initial = table.abi_fingerprint().unwrap();
        assert_eq!(table.abi_fingerprint.get().copied(), Some(Ok(initial)));
        assert_eq!(table.abi_fingerprint().unwrap(), initial);
        assert_eq!(table.abi_fingerprint.get().copied(), Some(Ok(initial)));

        table.extend_entries([registration(
            "abi_cache_extension",
            raises_badarg,
            BifCostModel::Constant(1),
        )]);
        assert!(table.abi_fingerprint.get().is_none());
        let extended = table.abi_fingerprint().unwrap();
        assert_ne!(extended, initial);

        table.require_wrapper_module("selected_dispatch_probe");
        assert!(table.abi_fingerprint.get().is_none());
        let wrapped_module = table.abi_fingerprint().unwrap();
        assert_ne!(wrapped_module, extended);

        let mut rustler = registration(
            "abi_cache_rustler",
            raises_badarg,
            BifCostModel::Constant(1),
        );
        rustler.cost_metadata = dreamvm_bif_traits::BifCostMetadata::declared(
            dreamvm_bif_traits::DeclaredBifCostProvenance::Explicit,
            dreamvm_bif_traits::ReductionChargeOwner::DispatchDescriptor,
            dreamvm_bif_traits::BifSchedule::Normal,
            dreamvm_bif_traits::NativeAuthoringSurface::Rustler,
            dreamvm_bif_traits::DeclaredBifCostKind::Literal,
            Some("1"),
        );
        table.extend_entries([rustler]);
        let with_rustler = table.abi_fingerprint().unwrap();
        table.require_wrapper_module_owner("selected_dispatch_probe", "dreamvm-bif-erlang");
        assert!(table.abi_fingerprint.get().is_none());
        let wrapped_owner = table.abi_fingerprint().unwrap();
        assert_ne!(wrapped_owner, with_rustler);

        table.extend_strict([registration(
            "abi_cache_strict_extension",
            raises_badarg,
            BifCostModel::Constant(1),
        )]);
        assert!(table.abi_fingerprint.get().is_none());
        assert_ne!(table.abi_fingerprint().unwrap(), wrapped_owner);
    }

    #[test]
    fn selected_extension_resolves_the_embedded_overlay_once() {
        static ROWS: [dreamvm_bif_traits::EmbeddedBifCost; 1] =
            [dreamvm_bif_traits::EmbeddedBifCost {
                pole: dreamvm_bif_traits::BifCostPole::Stateless,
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
            cost_metadata: dreamvm_bif_traits::BifCostMetadata::declared(
                dreamvm_bif_traits::DeclaredBifCostProvenance::Default,
                dreamvm_bif_traits::ReductionChargeOwner::DispatchDescriptor,
                dreamvm_bif_traits::BifSchedule::Normal,
                dreamvm_bif_traits::NativeAuthoringSurface::DreamBif,
                dreamvm_bif_traits::DeclaredBifCostKind::Default,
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
