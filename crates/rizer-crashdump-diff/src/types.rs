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

    /// Per-scheduler run-queue length deltas. One entry per `scheduler_id`
    /// present in both dumps where at least one run-queue length changed.
    /// Schedulers present in only one dump are skipped (count is node-stable).
    /// Sorted ascending by `scheduler_id`.
    pub scheduler_deltas: Vec<SchedulerDelta>,

    /// Dirty run-queue deltas for CPU and IO queues. One entry per queue type
    /// present in both dumps where at least one length changed.
    pub dirty_run_queue_deltas: Vec<DirtyRunQueueDelta>,

    /// Per-allocator stat deltas. One entry per allocator name present in
    /// both dumps with at least one changed, added, or removed stat.
    /// Sorted ascending by allocator name.
    pub allocator_deltas: Vec<AllocatorDelta>,

    /// Allocator instance names present only in dump b.
    pub allocators_added: Vec<String>,

    /// Allocator instance names present only in dump a.
    pub allocators_removed: Vec<String>,

    /// Atoms added and removed between the two atom tables.
    pub atom_table_delta: AtomTableDelta,

    /// Per-process coarse stack-trace deltas. One entry per process whose
    /// normalised frame sequence changed, or that appeared/disappeared.
    /// Sorted ascending by pid string.
    pub stack_trace_deltas: Vec<StackTraceDelta>,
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
    /// True when the atom count differs.
    pub atom_count_changed: bool,
    /// Atom count from dump a.
    pub atom_count_a: u32,
    /// Atom count from dump b.
    pub atom_count_b: u32,
    /// True when the triggering thread string differs.
    pub triggering_thread_changed: bool,
    /// Triggering thread verbatim from dump a.
    pub triggering_thread_a: String,
    /// Triggering thread verbatim from dump b.
    pub triggering_thread_b: String,
    /// True when the taints field differs (including None vs Some).
    pub taints_changed: bool,
    /// Taints from dump a. `None` when the field was absent.
    pub taints_a: Option<String>,
    /// Taints from dump b. `None` when the field was absent.
    pub taints_b: Option<String>,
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
    /// Old-heap word delta (b - a). `None` when either side lacks `old_heap_words`.
    pub old_heap_delta: Option<i64>,
    /// Young-heap unused-words delta (b - a). `None` when either side lacks
    /// `heap_unused`.
    pub heap_unused_delta: Option<i64>,
    /// Old-heap unused-words delta (b - a). `None` when either side lacks
    /// `old_heap_unused`.
    pub old_heap_unused_delta: Option<i64>,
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
        code_size: u64,
        /// Bytes the old (retained) code occupied in dump a, if any.
        old_code_size: Option<u64>,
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

// ---------------------------------------------------------------------------
// Scheduler axes
// ---------------------------------------------------------------------------

/// Run-queue length delta for one regular scheduler.
///
/// One entry per `scheduler_id` present in both dumps where at least one
/// run-queue length changed. Delta = b - a; negative when the queue shrank.
/// Sorted ascending by `scheduler_id`.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub struct SchedulerDelta {
    /// Scheduler number (from the `=scheduler:N` section tag).
    pub scheduler_id: u32,
    /// Max run-queue length delta (b - a).
    pub max_delta: i64,
    /// High-priority run-queue length delta (b - a).
    pub high_delta: i64,
    /// Normal-priority run-queue length delta (b - a).
    pub normal_delta: i64,
    /// Low-priority run-queue length delta (b - a).
    pub low_delta: i64,
    /// Port run-queue length delta (b - a).
    pub port_delta: i64,
    /// Sleep-info flags change. `Some((a_flags, b_flags))` when the verbatim
    /// flag strings differ between dumps.
    pub sleep_info_flags_changed: Option<(String, String)>,
    /// Sleep-info aux-work flags change. `Some((a, b))` when they differ.
    pub sleep_info_aux_work_changed: Option<(String, String)>,
    /// Current-port change. `Some((a, b))` when they differ; both sides are
    /// verbatim strings (`None` on a side becomes an empty string here, so
    /// that the outer `Option` means "differs").
    pub current_port_changed: Option<(Option<String>, Option<String>)>,
    /// Run-queue flags change. `Some((a, b))` when they differ.
    pub run_queue_flags_changed: Option<(String, String)>,
    /// Current-process change. `Some((a_pid, b_pid))` when they differ.
    pub current_process_changed: Option<(Option<rizer_symbols::Pid>, Option<rizer_symbols::Pid>)>,
    /// Current-process state change. `Some((a, b))` when they differ.
    pub current_process_state_changed: Option<(Option<String>, Option<String>)>,
    /// Current-process program-counter change. `Some((a, b))` when they differ.
    pub current_process_program_counter_changed: Option<(Option<String>, Option<String>)>,
}

/// Run-queue length delta for a dirty (CPU or IO) run queue.
///
/// One entry per queue type present in both dumps where at least one
/// length changed.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub struct DirtyRunQueueDelta {
    /// Whether this is the CPU or IO dirty run queue.
    pub queue_type: DirtyRunQueueKind,
    /// Max run-queue length delta (b - a).
    pub max_delta: i64,
    /// High-priority run-queue length delta (b - a).
    pub high_delta: i64,
    /// Normal-priority run-queue length delta (b - a).
    pub normal_delta: i64,
    /// Low-priority run-queue length delta (b - a).
    pub low_delta: i64,
    /// Port run-queue length delta (b - a).
    pub port_delta: i64,
}

/// Discriminates the two dirty run queues.
///
/// A local 2-variant enum mirroring `rizer_crashdump::DirtySchedulerType`
/// (which is public). The diff never inspects `DirtyRunQueue::queue_type`
/// -- it reads the `dirty_cpu_run_queue` / `dirty_io_run_queue` fields
/// directly -- so re-exporting the parent type would put it in this
/// crate's public API for no benefit. The local enum keeps the diff's
/// surface self-contained; a consumer correlating the two converts.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirtyRunQueueKind {
    /// Dirty CPU run queue (`=dirty_cpu_run_queue`).
    Cpu,
    /// Dirty IO run queue (`=dirty_io_run_queue`).
    Io,
}

// ---------------------------------------------------------------------------
// Allocator axis
// ---------------------------------------------------------------------------

/// Stat deltas for one allocator instance.
///
/// One entry per allocator name present in both dumps with at least one
/// changed, added, or removed stat or option, or when the versions string
/// differs. Sorted ascending by allocator name.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub struct AllocatorDelta {
    /// Allocator instance name (verbatim from the section tag, e.g.
    /// `"temp_alloc[0]"`, `"sys_alloc"`).
    pub name: String,
    /// Per-stat changes. Only stats that changed, appeared, or disappeared
    /// are included.
    pub stat_changes: Vec<AllocatorStatChange>,
    /// Per-option changes. Only options that changed, appeared, or disappeared
    /// are included.
    pub options_changes: Vec<AllocatorOptionChange>,
    /// Versions string change. `Some((a_versions, b_versions))` when the
    /// versions strings differ (including `None` vs `Some`).
    pub versions_changed: Option<(Option<String>, Option<String>)>,
}

/// Change for one stat key within an allocator instance.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub struct AllocatorStatChange {
    /// Stat key (e.g. `"mbcs blocks[temp_alloc] count"`).
    pub key: String,
    /// The nature of the change.
    pub change: StatChange,
}

/// Change for one option key within an allocator instance.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub struct AllocatorOptionChange {
    /// Option key (e.g. `"sbct"`).
    pub key: String,
    /// The nature of the change.
    pub change: StatChange,
}

/// Classification of a single allocator-stat change.
///
/// When a key is present in both dumps with differing values: `Numeric` if
/// both sides parse as `i64` (whole trimmed string, no unit stripping),
/// otherwise `Text`. A key only in b is `Added`; only in a is `Removed`.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub enum StatChange {
    /// Both sides parsed as integers; the numeric delta is available.
    Numeric {
        /// Value in dump a.
        from: i64,
        /// Value in dump b.
        to: i64,
    },
    /// Values differ but at least one is not a bare integer.
    Text {
        /// Value in dump a.
        from: String,
        /// Value in dump b.
        to: String,
    },
    /// Key present only in dump b (new stat in newer OTP version).
    Added(String),
    /// Key present only in dump a (stat removed in newer OTP version).
    Removed(String),
}

// ---------------------------------------------------------------------------
// Atom-table axis
// ---------------------------------------------------------------------------

/// Set-difference between the atom tables of two crash dumps.
///
/// Both sets are sorted (atoms are `Ord` by their string representation).
/// A self-diff produces empty vecs for both fields.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Default)]
pub struct AtomTableDelta {
    /// Atoms present in dump b but not dump a.
    pub added: Vec<rizer_symbols::Atom>,
    /// Atoms present in dump a but not dump b.
    pub removed: Vec<rizer_symbols::Atom>,
}

// ---------------------------------------------------------------------------
// Stack-trace axis
// ---------------------------------------------------------------------------

/// Coarse stack-trace delta for one process.
///
/// Sorted ascending by pid string.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub struct StackTraceDelta {
    /// The process identifier.
    pub pid: rizer_symbols::Pid,
    /// The nature of the change.
    pub change: StackChange,
}

/// Classification of a process stack-trace change.
///
/// Frames are normalised: each `StackFrame.mfa` that is `Some` has its
/// trailing ` + <offset>` stripped (split once on `" + "`, take the head).
/// Frames with `mfa == None` are dropped from the comparison.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub enum StackChange {
    /// Process present in both dumps but normalised frame sequences differ.
    Diverged {
        /// Normalised frames from dump a.
        from: Vec<String>,
        /// Normalised frames from dump b.
        to: Vec<String>,
    },
    /// Process present only in dump b.
    ProcessAdded {
        /// Normalised frames from dump b.
        frames: Vec<String>,
    },
    /// Process present only in dump a.
    ProcessRemoved {
        /// Normalised frames from dump a.
        frames: Vec<String>,
    },
}

/// Classification of an ETS table change between two dumps.
///
/// `Grew` vs `Shrunk` is decided by the size delta; same-size-but-different-
/// memory entries surface under whichever direction the memory delta points.
/// `Fragmented` covers the opposite-direction case where object count and
/// memory move in different directions (e.g. deletions left behind bucket
/// slots, or large keys were replaced by small ones).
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
    /// Table grew in size or memory between dumps (size_delta >= 0 and
    /// mem_delta >= 0 with at least one > 0, or same-size-mem-grew case).
    Grew {
        /// Object count in dump a.
        old_size: u64,
        /// Object count in dump b.
        new_size: u64,
        /// Memory in dump a.
        old_memory: u64,
        /// Memory in dump b.
        new_memory: u64,
        /// Hash-bucket count delta (b - a). `None` when either side lacks
        /// `buckets`.
        buckets_delta: Option<i64>,
        /// Average chain length delta (b - a). `None` when either side lacks
        /// `chain_length_avg`.
        chain_length_avg_delta: Option<f64>,
        /// Max chain length delta (b - a). `None` when either side lacks
        /// `chain_length_max`.
        chain_length_max_delta: Option<i64>,
        /// Min chain length delta (b - a). `None` when either side lacks
        /// `chain_length_min`.
        chain_length_min_delta: Option<i64>,
        /// Chain-length std-dev delta (b - a). `None` when either side lacks
        /// `chain_length_std_dev`.
        chain_length_std_dev_delta: Option<f64>,
        /// Expected chain-length std-dev delta (b - a). `None` when either
        /// side lacks `chain_length_expected_std_dev`.
        chain_length_expected_std_dev_delta: Option<f64>,
        /// Fixed-flag change. `Some((a_fixed, b_fixed))` when the flag differs.
        fixed_changed: Option<(bool, bool)>,
        /// Compressed-flag change. `Some((a, b))` when they differ.
        compressed_changed: Option<(bool, bool)>,
        /// Write-concurrency setting change. `Some((a, b))` when they differ;
        /// values are verbatim strings (`"true"`, `"false"`, `"auto"`).
        write_concurrency_changed: Option<(String, String)>,
        /// Read-concurrency flag change. `Some((a, b))` when they differ.
        read_concurrency_changed: Option<(bool, bool)>,
        /// Protection level change. `Some((a, b))` when they differ; values
        /// are verbatim strings (`"public"`, `"protected"`, `"private"`).
        protection_changed: Option<(String, String)>,
    },
    /// Table shrank in size or memory between dumps (size_delta <= 0 and
    /// mem_delta <= 0 with at least one < 0, or same-size-mem-shrunk case).
    Shrunk {
        /// Object count in dump a.
        old_size: u64,
        /// Object count in dump b.
        new_size: u64,
        /// Memory in dump a.
        old_memory: u64,
        /// Memory in dump b.
        new_memory: u64,
        /// Hash-bucket count delta (b - a). `None` when either side lacks
        /// `buckets`.
        buckets_delta: Option<i64>,
        /// Average chain length delta (b - a). `None` when either side lacks
        /// `chain_length_avg`.
        chain_length_avg_delta: Option<f64>,
        /// Max chain length delta (b - a). `None` when either side lacks
        /// `chain_length_max`.
        chain_length_max_delta: Option<i64>,
        /// Min chain length delta (b - a). `None` when either side lacks
        /// `chain_length_min`.
        chain_length_min_delta: Option<i64>,
        /// Chain-length std-dev delta (b - a). `None` when either side lacks
        /// `chain_length_std_dev`.
        chain_length_std_dev_delta: Option<f64>,
        /// Expected chain-length std-dev delta (b - a). `None` when either
        /// side lacks `chain_length_expected_std_dev`.
        chain_length_expected_std_dev_delta: Option<f64>,
        /// Fixed-flag change. `Some((a_fixed, b_fixed))` when the flag differs.
        fixed_changed: Option<(bool, bool)>,
        /// Compressed-flag change. `Some((a, b))` when they differ.
        compressed_changed: Option<(bool, bool)>,
        /// Write-concurrency setting change. `Some((a, b))` when they differ.
        write_concurrency_changed: Option<(String, String)>,
        /// Read-concurrency flag change. `Some((a, b))` when they differ.
        read_concurrency_changed: Option<(bool, bool)>,
        /// Protection level change. `Some((a, b))` when they differ.
        protection_changed: Option<(String, String)>,
    },
    /// Object count and memory moved in opposite directions, signalling
    /// hash-table fragmentation (deleted entries didn't free underlying
    /// buckets) or key-size shift. Surfaces as a distinct outcome rather
    /// than misclassifying as `Grew`/`Shrunk`.
    Fragmented {
        /// Object count in dump a.
        old_size: u64,
        /// Object count in dump b.
        new_size: u64,
        /// Memory in dump a.
        old_memory: u64,
        /// Memory in dump b.
        new_memory: u64,
        /// Hash-bucket count delta (b - a). `None` when either side lacks
        /// `buckets`.
        buckets_delta: Option<i64>,
        /// Average chain length delta (b - a). `None` when either side lacks
        /// `chain_length_avg`.
        chain_length_avg_delta: Option<f64>,
        /// Max chain length delta (b - a). `None` when either side lacks
        /// `chain_length_max`.
        chain_length_max_delta: Option<i64>,
        /// Min chain length delta (b - a). `None` when either side lacks
        /// `chain_length_min`.
        chain_length_min_delta: Option<i64>,
        /// Chain-length std-dev delta (b - a). `None` when either side lacks
        /// `chain_length_std_dev`.
        chain_length_std_dev_delta: Option<f64>,
        /// Expected chain-length std-dev delta (b - a). `None` when either
        /// side lacks `chain_length_expected_std_dev`.
        chain_length_expected_std_dev_delta: Option<f64>,
        /// Fixed-flag change. `Some((a_fixed, b_fixed))` when the flag differs.
        fixed_changed: Option<(bool, bool)>,
        /// Compressed-flag change. `Some((a, b))` when they differ.
        compressed_changed: Option<(bool, bool)>,
        /// Write-concurrency setting change. `Some((a, b))` when they differ.
        write_concurrency_changed: Option<(String, String)>,
        /// Read-concurrency flag change. `Some((a, b))` when they differ.
        read_concurrency_changed: Option<(bool, bool)>,
        /// Protection level change. `Some((a, b))` when they differ.
        protection_changed: Option<(String, String)>,
    },
}
