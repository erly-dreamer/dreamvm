//! Public types for [`rizer_crashdump_diff`].
//!
//! All types are owned (no lifetimes) so consumers can hold a diff value
//! independently of the input dumps -- serialised to disk, shipped over the
//! wire, or stored in a data structure that outlives the dump buffers.
//!
//! See `docs/crates/rizer-crashdump-diff.md` for the complete output-shape
//! spec and per-axis diff semantics.

/// Combined structural diff over two crash dumps.
///
/// Produced by [`crate::diff`]. Each axis is independent; consumers
/// access only the axes they care about.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Default)]
pub struct CrashDumpDiff {
    /// Header field deltas: slogan, system version, creation timestamps.
    pub header: HeaderDelta,

    /// Per-bucket memory deltas, one entry per memory category present in
    /// either dump. Raw bytes and percent change; no thresholding --
    /// consumers filter to taste. Sorted ascending by category name.
    pub memory: Vec<MemoryCategoryDelta>,

    /// Net change in process count (b - a). Negative when processes have
    /// exited; positive when new ones spawned.
    pub process_count_delta: i64,

    /// Per-process heap-word deltas for processes present in both dumps.
    /// Both growth (positive delta) and shrinkage (negative delta) surface
    /// here. Sorted by `delta.abs()` descending; pid string tie-break.
    pub heap_deltas: Vec<HeapDelta>,

    /// Loaded-module deltas: added, removed, version-changed, hot-code-load.
    /// Sorted ascending by module name.
    pub modules: Vec<ModuleDelta>,

    /// Spawned-as MFA distribution deltas: per-MFA process count change.
    /// Raw counts on both sides; no thresholding. Sorted ascending by MFA
    /// string. Only processes with a `spawned_as` value contribute.
    pub spawned_as: Vec<SpawnedAsDelta>,

    /// ETS table deltas: added, removed, grew, shrunk. Registered tables
    /// only at v0.1 (unnamed tables skipped; see scope doc open questions).
    /// Sorted ascending by table name.
    pub ets_tables: Vec<EtsTableDelta>,
}

/// Header field deltas between two crash dumps.
///
/// Slogan, system version, and creation timestamps are diagnostic strings;
/// both sides are carried so consumers can render side-by-side. No
/// structural parse of the version string -- the inspector's
/// `extract_otp_version` heuristic is presentation-layer policy.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Default)]
pub struct HeaderDelta {
    /// True when the slogan differs between the two dumps.
    pub slogan_changed: bool,
    /// Slogan verbatim from dump a.
    pub slogan_a: String,
    /// Slogan verbatim from dump b.
    pub slogan_b: String,
    /// True when the system version string differs.
    pub system_version_changed: bool,
    /// System version verbatim from dump a.
    pub system_version_a: String,
    /// System version verbatim from dump b.
    pub system_version_b: String,
    /// Creation timestamp verbatim from dump a.
    pub created_a: String,
    /// Creation timestamp verbatim from dump b.
    pub created_b: String,
}

/// Memory delta for one named bucket across two dumps.
///
/// Missing buckets (older OTP, partial dump) appear as zero on the absent
/// side. `pct_change` is `None` when `bytes_a` was zero (avoids inf / NaN
/// for new buckets).
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub struct MemoryCategoryDelta {
    /// Bucket name: "total", "processes", "system", "atom", "binary",
    /// "code", "ets", or any other bucket the dump emitted.
    pub name: String,
    /// Bytes in dump a.
    pub bytes_a: u64,
    /// Bytes in dump b.
    pub bytes_b: u64,
    /// Byte difference (b - a); signed.
    pub delta: i64,
    /// Percentage change relative to a, or `None` when a was zero.
    pub pct_change: Option<f64>,
}

/// Heap-word delta for one process present in both dumps.
///
/// Both growth (positive `delta`) and shrinkage (negative `delta`) surface
/// here. Sort order: `delta.abs()` descending, pid string tie-break.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub struct HeapDelta {
    /// Process identifier.
    pub pid: rizer_symbols::Pid,
    /// Registered name on the b-side (the "new" or "after" dump), if any.
    ///
    /// Naming convention: the unsuffixed field is always the b-side value;
    /// the `_a`-suffixed field is the a-side ("old" or "before") value. This
    /// mirrors the general `delta = b - a` orientation used throughout
    /// `CrashDumpDiff`. Consumers that only display a single name should
    /// prefer `registered_name` (b-side); consumers doing rename or
    /// unregister detection compare both fields.
    pub registered_name: Option<rizer_symbols::Atom>,
    /// Registered name on the a-side (the "old" or "before" dump), if any.
    pub registered_name_a: Option<rizer_symbols::Atom>,
    /// Spawned-as MFA at b-side, carried for display convenience.
    /// `None` when the dump omitted it.
    pub spawned_as: Option<String>,
    /// Total heap words in dump a.
    pub heap_words_a: u64,
    /// Total heap words in dump b.
    pub heap_words_b: u64,
    /// Word delta (b - a); signed. Both growth and shrinkage surface.
    pub delta: i64,
    /// Percentage change relative to a, or `None` when a was zero.
    pub pct_change: Option<f64>,
}

/// Module delta: one entry per module that changed, appeared, or disappeared.
///
/// Sort order: ascending by module name.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub struct ModuleDelta {
    /// The module atom.
    pub module: rizer_symbols::Atom,
    /// The nature of the change.
    pub change: ModuleChange,
}

/// Classification of a loaded-module change between two dumps.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub enum ModuleChange {
    /// Module present only in dump b.
    Added {
        /// Bytes in the current version of the module's code.
        current_code_size: u64,
    },
    /// Module present only in dump a.
    Removed {
        /// Bytes the code occupied in dump a.
        old_code_size: u64,
    },
    /// Current-code size changed between dumps; no old-code retained on
    /// either side (hot-code-load path is classified under `HotCodeLoad`).
    VersionChanged {
        /// Current code size in dump a.
        old_current: u64,
        /// Old code size in dump a, if any.
        old_old: Option<u64>,
        /// Current code size in dump b.
        new_current: u64,
        /// Old code size in dump b, if any.
        new_old: Option<u64>,
    },
    /// Old code retained on the b-side, indicating a hot code load happened
    /// between dumps.
    HotCodeLoad {
        /// Bytes in the current code version on b-side.
        current_size: u64,
        /// Bytes retained from the previous code version on b-side.
        old_code_size: u64,
    },
}

/// Spawned-as MFA distribution delta: process count change for one MFA.
///
/// `before_count` and `after_count` are the raw process counts on each side.
/// Consumers threshold to taste; this crate emits every MFA that appears in
/// the union of both distributions.
///
/// Sort order: ascending by MFA string.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub struct SpawnedAsDelta {
    /// Module:function/args string. The dump emits MFA in source-or-arity
    /// form; the diff renders it to a single string for set-difference keying.
    pub mfa: String,
    /// Process count in dump a.
    pub before_count: usize,
    /// Process count in dump b.
    pub after_count: usize,
}

/// ETS table delta: one entry per registered table that changed, appeared,
/// or disappeared.
///
/// Unnamed tables (anonymous `ets:new/2`) are skipped at v0.1: their only
/// cross-dump identity is the runtime-assigned `tid`, and matching tids
/// across two independently-running emulators is not meaningful. See scope
/// doc open questions.
///
/// Sort order: ascending by table name.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub struct EtsTableDelta {
    /// Registered table name.
    pub name: rizer_symbols::Atom,
    /// The nature of the change.
    pub change: EtsChange,
}

/// Classification of an ETS table change between two dumps.
///
/// Grew vs Shrunk is decided by the size delta; same-size-but-different-
/// memory entries surface under whichever direction the memory delta points.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub enum EtsChange {
    /// Table present only in dump b.
    Added {
        /// Number of objects in the table.
        size: u64,
        /// Bytes consumed by the table.
        memory_bytes: u64,
    },
    /// Table present only in dump a.
    Removed {
        /// Number of objects the table had.
        size: u64,
        /// Bytes the table consumed.
        memory_bytes: u64,
    },
    /// Table grew in size or memory between dumps.
    Grew {
        /// Object count in dump a.
        old_size: u64,
        /// Object count in dump b.
        new_size: u64,
        /// Memory in dump a.
        old_memory: u64,
        /// Memory in dump b.
        new_memory: u64,
    },
    /// Table shrank in size or memory between dumps.
    Shrunk {
        /// Object count in dump a.
        old_size: u64,
        /// Object count in dump b.
        new_size: u64,
        /// Memory in dump a.
        old_memory: u64,
        /// Memory in dump b.
        new_memory: u64,
    },
}
