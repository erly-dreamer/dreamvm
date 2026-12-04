//! Key and flag enums for the system-info BIF family.
//!
//! Each variant corresponds to a documented OTP argument. Keys whose
//! reply shape is rich (such as `cpu_topology`, `allocator`,
//! `check_io`) still appear in the enum but decode to
//! [`SystemInfoValue::OpaqueTerm`].
//!
//! [`SystemInfoValue::OpaqueTerm`]: crate::system_info::SystemInfoValue::OpaqueTerm

use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// SystemInfoKey
// ---------------------------------------------------------------------------

/// The variant argument for `system_info({cpu_topology, Variant})`.
///
/// Reference: `erts/preloaded/src/erlang.erl::system_info/1` spec line 10433;
/// C handler at `erl_bif_info.c:2541-2545`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CpuTopologyVariant {
    /// `defined` -- the topology as configured at startup.
    Defined,
    /// `detected` -- the topology detected by ERTS at startup.
    Detected,
    /// `used` -- the subset of the topology currently in use.
    Used,
}

impl CpuTopologyVariant {
    pub(crate) fn atom_name(self) -> &'static str {
        match self {
            Self::Defined => "defined",
            Self::Detected => "detected",
            Self::Used => "used",
        }
    }
}

/// A single key for `erlang:system_info/1`.
///
/// Reference: `erts/preloaded/src/erlang.erl::system_info/1` spec,
/// lines 10409-10510.
///
/// Keys whose reply shape is rich (`allocator`, `cpu_topology`,
/// `dist_ctrl`, `procs`, ...) are present in this enum but decode to
/// [`SystemInfoValue::OpaqueTerm`]; the raw term is passed through for
/// the caller to interpret.
///
/// [`SystemInfoValue::OpaqueTerm`]: crate::system_info::SystemInfoValue::OpaqueTerm
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SystemInfoKey {
    // ----- Identity / version -----
    /// `system_version` -- `string()`.
    SystemVersion,
    /// `otp_release` -- `string()` (e.g. `"28"`).
    OtpRelease,
    /// `version` -- `string()` (ERTS version).
    Version,
    /// `system_architecture` -- `string()`.
    SystemArchitecture,
    /// `machine` -- `string()`.
    Machine,
    /// `driver_version` -- `string()`.
    DriverVersion,
    /// `nif_version` -- `string()`.
    NifVersion,
    /// `emu_flavor` -- `emu | jit`.
    EmuFlavor,
    /// `emu_type` -- `opt | debug | gcov | valgrind | asan | gprof | lcnt | frmptr`.
    EmuType,
    /// `build_type` -- same atom set as `EmuType`.
    BuildType,
    /// `compat_rel` -- the active OTP compatibility release.
    CompatRel,
    /// `os_type` -- `{unix | win32, atom()}`.
    OsType,
    /// `os_version` -- `{non_neg_integer(), non_neg_integer(), non_neg_integer()}`.
    OsVersion,
    /// `endian` -- `big | little`.
    Endian,
    /// `break_ignored` -- `boolean()`.
    BreakIgnored,

    // ----- Counts / limits -----
    /// `process_count` -- `pos_integer()`.
    ProcessCount,
    /// `process_limit` -- `pos_integer()`.
    ProcessLimit,
    /// `port_count` -- `non_neg_integer()`.
    PortCount,
    /// `port_limit` -- `pos_integer()`.
    PortLimit,
    /// `atom_count` -- `pos_integer()`.
    AtomCount,
    /// `atom_limit` -- `pos_integer()`.
    AtomLimit,
    /// `ets_count` -- `pos_integer()`.
    EtsCount,
    /// `ets_limit` -- `pos_integer()`.
    EtsLimit,
    /// `ets_realloc_moves` -- `boolean()`.
    EtsReallocMoves,
    /// `ets_always_compress` -- `boolean()`.
    EtsAlwaysCompress,

    // ----- Schedulers -----
    /// `schedulers` -- `pos_integer()`.
    Schedulers,
    /// `schedulers_online` -- `pos_integer()`.
    SchedulersOnline,
    /// `logical_processors` -- `unknown | pos_integer()`.
    LogicalProcessors,
    /// `logical_processors_online` -- `unknown | pos_integer()`.
    LogicalProcessorsOnline,
    /// `logical_processors_available` -- `unknown | pos_integer()`.
    LogicalProcessorsAvailable,
    /// `dirty_cpu_schedulers` -- `non_neg_integer()`.
    DirtyCpuSchedulers,
    /// `dirty_cpu_schedulers_online` -- `non_neg_integer()`.
    DirtyCpuSchedulersOnline,
    /// `dirty_io_schedulers` -- `non_neg_integer()`.
    DirtyIoSchedulers,
    /// `smp_support` -- `boolean()`.
    SmpSupport,

    // ----- GC defaults / limits -----
    /// `wordsize` -- `4 | 8` (external wordsize; same as `{wordsize, external}`).
    Wordsize,
    /// `{wordsize, internal}` -- `4 | 8` (internal word size; may differ from
    /// external on some specialty builds).
    ///
    /// Reference: `erlang.erl:10505`; C handler `erl_bif_info.c:2520-2527`.
    WordsizeInternal,
    /// `{wordsize, external}` -- `4 | 8` (external/ABI word size).
    ///
    /// Reference: `erlang.erl:10505`; C handler `erl_bif_info.c:2520-2527`.
    WordsizeExternal,
    /// `heap_sizes` -- `[non_neg_integer()]`.
    HeapSizes,
    /// `creation` -- `integer()`.
    Creation,

    // ----- Time / lifecycle -----
    /// `start_time` -- `integer()`.
    StartTime,
    /// `end_time` -- `non_neg_integer()`.
    EndTime,
    /// `time_correction` -- `boolean()`.
    TimeCorrection,
    /// `time_offset` -- `preliminary | final | volatile`.
    TimeOffset,
    /// `time_warp_mode` -- `no_time_warp | single_time_warp | multi_time_warp`.
    TimeWarpMode,

    // ----- Distribution -----
    /// `async_dist` -- `boolean()` (OTP 25.3+).
    AsyncDist,
    /// `kernel_poll` -- `boolean()`.
    KernelPoll,
    /// `debug_compiled` -- `boolean()`.
    DebugCompiled,
    /// `thread_pool_size` -- `non_neg_integer()`.
    ThreadPoolSize,

    // ----- Widened keys (OTP-28 coverage) -----
    /// `allocated_areas` -- `[tuple()]`. Decoded as `OpaqueTerm`; sub-shape
    /// is allocator-specific and complex.
    AllocatedAreas,
    /// `allocator` -- `{Allocator, Version, Features, Settings}`. Decoded as
    /// `OpaqueTerm`; the nested proplist shape is caller-specific.
    Allocator,
    /// `{allocator, Alloc}` -- per-instance allocator info. Decoded as
    /// `OpaqueTerm`; allocator sub-shape is caller-specific.
    ///
    /// Reference: `erlang.erl:10419`; C handler `erl_bif_info.c:2528-2537`.
    AllocatorInfo(erly_symbols::Atom),
    /// `{allocator_sizes, Alloc}` -- per-allocator size breakdown. Decoded as
    /// `OpaqueTerm`; no atom-only equivalent exists for this key.
    ///
    /// Reference: `erlang.erl:10423`; C handler `erl_bif_info.c:2508-2518`.
    AllocatorSizes(erly_symbols::Atom),
    /// `alloc_util_allocators` -- `[atom()]`.
    AllocUtilAllocators,
    /// `c_compiler_used` -- `{atom(), term()}`. Decoded as `OpaqueTerm`.
    CCompilerUsed,
    /// `check_io` -- `[_]`. Decoded as `OpaqueTerm`.
    CheckIo,
    /// `cpu_topology` -- nested topology term. Decoded as `OpaqueTerm`.
    CpuTopology,
    /// `{cpu_topology, defined | detected | used}` -- topology variant
    /// selection. Decoded as `OpaqueTerm`; topology sub-shape is complex.
    ///
    /// Reference: `erlang.erl:10433`; C handler `erl_bif_info.c:2541-2545`.
    CpuTopologyVariant(CpuTopologyVariant),
    /// `cpu_quota` -- `pos_integer() | unknown`.
    CpuQuota,
    /// `delayed_node_table_gc` -- `infinity | non_neg_integer()`.
    DelayedNodeTableGc,
    /// `dist` -- `binary()`.
    Dist,
    /// `dist_buf_busy_limit` -- `non_neg_integer()`.
    DistBufBusyLimit,
    /// `dist_ctrl` -- `[{node(), port() | pid()}]`. Decoded as `OpaqueTerm`.
    DistCtrl,
    /// `dynamic_trace` -- `none | dtrace | systemtap`.
    DynamicTrace,
    /// `dynamic_trace_probes` -- `boolean()`.
    DynamicTraceProbes,
    /// `eager_check_io` -- `boolean()`.
    EagerCheckIo,
    /// `embedded_3pps` -- `#{included := [atom()], excluded := [atom()]}`.
    /// Decoded as `OpaqueTerm`.
    Embedded3pps,
    /// `fullsweep_after` -- `{fullsweep_after, non_neg_integer()}`. Decoded as `OpaqueTerm`.
    FullsweepAfter,
    /// `garbage_collection` -- `garbage_collection_defaults()`. Decoded as `OpaqueTerm`.
    GarbageCollection,
    /// `halt_flush_timeout` -- `non_neg_integer() | infinity`.
    HaltFlushTimeout,
    /// `heap_type` -- `private`. Decoded as `OpaqueTerm`.
    HeapType,
    /// `info` -- `binary()`.
    Info,
    /// `loaded` -- `binary()`.
    Loaded,
    /// `max_heap_size` -- `{max_heap_size, MaxHeapSize}`. Decoded as `OpaqueTerm`.
    MaxHeapSize,
    /// `message_queue_data` -- `off_heap | on_heap`. Decoded as `OpaqueTerm`.
    MessageQueueData,
    /// `min_heap_size` -- `{min_heap_size, pos_integer()}`. Decoded as `OpaqueTerm`.
    MinHeapSize,
    /// `min_bin_vheap_size` -- `{min_bin_vheap_size, pos_integer()}`. Decoded as `OpaqueTerm`.
    MinBinVheapSize,
    /// `modified_timing_level` -- `integer() | undefined`. Decoded as `OpaqueTerm`.
    ModifiedTimingLevel,
    /// `multi_scheduling` -- `disabled | blocked | blocked_normal | enabled`.
    MultiScheduling,
    /// `multi_scheduling_blockers` -- `[pid()]`. Decoded as `OpaqueTerm`.
    MultiSchedulingBlockers,
    /// `normal_multi_scheduling_blockers` -- `[pid()]`. Decoded as `OpaqueTerm`.
    NormalMultiSchedulingBlockers,
    /// `os_monotonic_time_source` -- `[{atom(), term()}]`. Decoded as `OpaqueTerm`.
    OsMonotonicTimeSource,
    /// `os_system_time_source` -- `[{atom(), term()}]`. Decoded as `OpaqueTerm`.
    OsSystemTimeSource,
    /// `outstanding_system_requests_limit` -- `1..134217727`.
    OutstandingSystemRequestsLimit,
    /// `port_parallelism` -- `boolean()`.
    PortParallelism,
    /// `procs` -- `binary()`.
    Procs,
    /// `scheduler_bind_type` -- `scheduler_bind_type()`. Decoded as `OpaqueTerm`.
    SchedulerBindType,
    /// `scheduler_bindings` -- `tuple()`. Decoded as `OpaqueTerm`.
    SchedulerBindings,
    /// `scheduler_id` -- `pos_integer()` (the calling scheduler's ID).
    SchedulerId,
    /// `sequential_tracer` -- `{sequential_tracer, false | pid() | port() | {module(), term()}}`.
    SequentialTracer,
    /// `snifs` -- `[{module(), atom(), arity()}]`.
    Snifs,
    /// `system_logger` -- `logger | undefined | pid()`.
    SystemLogger,
    /// `threads` -- `boolean()`.
    Threads,
    /// `tolerant_timeofday` -- `enabled | disabled`.
    TolerantTimeofday,
    /// `trace_control_word` -- `non_neg_integer()`.
    TraceControlWord,
    /// `update_cpu_info` -- `changed | unchanged`.
    UpdateCpuInfo,
}

impl SystemInfoKey {
    /// Every `system_info` key this codec supports, in a stable order.
    ///
    /// Callers querying the full surface delegate here so a newly
    /// added variant flows through automatically.
    pub const ALL: &'static [SystemInfoKey] = &[
        Self::SystemVersion,
        Self::OtpRelease,
        Self::Version,
        Self::SystemArchitecture,
        Self::Machine,
        Self::DriverVersion,
        Self::NifVersion,
        Self::EmuFlavor,
        Self::EmuType,
        Self::BuildType,
        Self::CompatRel,
        Self::OsType,
        Self::OsVersion,
        Self::Endian,
        Self::BreakIgnored,
        Self::ProcessCount,
        Self::ProcessLimit,
        Self::PortCount,
        Self::PortLimit,
        Self::AtomCount,
        Self::AtomLimit,
        Self::EtsCount,
        Self::EtsLimit,
        Self::EtsReallocMoves,
        Self::EtsAlwaysCompress,
        Self::Schedulers,
        Self::SchedulersOnline,
        Self::LogicalProcessors,
        Self::LogicalProcessorsOnline,
        Self::LogicalProcessorsAvailable,
        Self::DirtyCpuSchedulers,
        Self::DirtyCpuSchedulersOnline,
        Self::DirtyIoSchedulers,
        Self::SmpSupport,
        Self::Wordsize,
        Self::HeapSizes,
        Self::Creation,
        Self::StartTime,
        Self::EndTime,
        Self::TimeCorrection,
        Self::TimeOffset,
        Self::TimeWarpMode,
        Self::AsyncDist,
        Self::KernelPoll,
        Self::DebugCompiled,
        Self::ThreadPoolSize,
        Self::AllocatedAreas,
        Self::Allocator,
        Self::AllocUtilAllocators,
        Self::CCompilerUsed,
        Self::CheckIo,
        Self::CpuTopology,
        Self::CpuQuota,
        Self::DelayedNodeTableGc,
        Self::Dist,
        Self::DistBufBusyLimit,
        Self::DistCtrl,
        Self::DynamicTrace,
        Self::DynamicTraceProbes,
        Self::EagerCheckIo,
        Self::Embedded3pps,
        Self::FullsweepAfter,
        Self::GarbageCollection,
        Self::HaltFlushTimeout,
        Self::HeapType,
        Self::Info,
        Self::Loaded,
        Self::MaxHeapSize,
        Self::MessageQueueData,
        Self::MinHeapSize,
        Self::MinBinVheapSize,
        Self::ModifiedTimingLevel,
        Self::MultiScheduling,
        Self::MultiSchedulingBlockers,
        Self::NormalMultiSchedulingBlockers,
        Self::OsMonotonicTimeSource,
        Self::OsSystemTimeSource,
        Self::OutstandingSystemRequestsLimit,
        Self::PortParallelism,
        Self::Procs,
        Self::SchedulerBindType,
        Self::SchedulerBindings,
        Self::SchedulerId,
        Self::SequentialTracer,
        Self::Snifs,
        Self::SystemLogger,
        Self::Threads,
        Self::TolerantTimeofday,
        Self::TraceControlWord,
        Self::UpdateCpuInfo,
    ];

    /// The atom name OTP expects for this key.
    ///
    /// Only valid for atom-keyed variants (all of `ALL`). The five
    /// parameterized variants (`WordsizeInternal`, `WordsizeExternal`,
    /// `AllocatorInfo`, `AllocatorSizes`, `CpuTopologyVariant`) have no
    /// atom name: OTP addresses them with a `{KeyAtom, Arg}` tuple, which
    /// [`encode_system_info_call`](crate::system_info::encode_system_info_call)
    /// builds for you.
    ///
    /// # Panics
    ///
    /// Panics when called on a parameterized variant. Encode such keys
    /// with `encode_system_info_call` or query them through the client
    /// methods (which accept every variant) instead of building the wire
    /// term by hand.
    pub fn atom_name(self) -> &'static str {
        match self {
            Self::SystemVersion => "system_version",
            Self::OtpRelease => "otp_release",
            Self::Version => "version",
            Self::SystemArchitecture => "system_architecture",
            Self::Machine => "machine",
            Self::DriverVersion => "driver_version",
            Self::NifVersion => "nif_version",
            Self::EmuFlavor => "emu_flavor",
            Self::EmuType => "emu_type",
            Self::BuildType => "build_type",
            Self::CompatRel => "compat_rel",
            Self::OsType => "os_type",
            Self::OsVersion => "os_version",
            Self::Endian => "endian",
            Self::BreakIgnored => "break_ignored",
            Self::ProcessCount => "process_count",
            Self::ProcessLimit => "process_limit",
            Self::PortCount => "port_count",
            Self::PortLimit => "port_limit",
            Self::AtomCount => "atom_count",
            Self::AtomLimit => "atom_limit",
            Self::EtsCount => "ets_count",
            Self::EtsLimit => "ets_limit",
            Self::EtsReallocMoves => "ets_realloc_moves",
            Self::EtsAlwaysCompress => "ets_always_compress",
            Self::Schedulers => "schedulers",
            Self::SchedulersOnline => "schedulers_online",
            Self::LogicalProcessors => "logical_processors",
            Self::LogicalProcessorsOnline => "logical_processors_online",
            Self::LogicalProcessorsAvailable => "logical_processors_available",
            Self::DirtyCpuSchedulers => "dirty_cpu_schedulers",
            Self::DirtyCpuSchedulersOnline => "dirty_cpu_schedulers_online",
            Self::DirtyIoSchedulers => "dirty_io_schedulers",
            Self::SmpSupport => "smp_support",
            Self::Wordsize => "wordsize",
            Self::WordsizeInternal | Self::WordsizeExternal => {
                panic!(
                    "WordsizeInternal/WordsizeExternal are tuple-form keys with no atom name; encode them with encode_system_info_call"
                )
            }
            Self::HeapSizes => "heap_sizes",
            Self::Creation => "creation",
            Self::StartTime => "start_time",
            Self::EndTime => "end_time",
            Self::TimeCorrection => "time_correction",
            Self::TimeOffset => "time_offset",
            Self::TimeWarpMode => "time_warp_mode",
            Self::AsyncDist => "async_dist",
            Self::KernelPoll => "kernel_poll",
            Self::DebugCompiled => "debug_compiled",
            Self::ThreadPoolSize => "thread_pool_size",
            Self::AllocatedAreas => "allocated_areas",
            Self::Allocator => "allocator",
            Self::AllocatorInfo(_) | Self::AllocatorSizes(_) | Self::CpuTopologyVariant(_) => {
                panic!(
                    "AllocatorInfo/AllocatorSizes/CpuTopologyVariant are tuple-form keys with no atom name; encode them with encode_system_info_call"
                )
            }
            Self::AllocUtilAllocators => "alloc_util_allocators",
            Self::CCompilerUsed => "c_compiler_used",
            Self::CheckIo => "check_io",
            Self::CpuTopology => "cpu_topology",
            Self::CpuQuota => "cpu_quota",
            Self::DelayedNodeTableGc => "delayed_node_table_gc",
            Self::Dist => "dist",
            Self::DistBufBusyLimit => "dist_buf_busy_limit",
            Self::DistCtrl => "dist_ctrl",
            Self::DynamicTrace => "dynamic_trace",
            Self::DynamicTraceProbes => "dynamic_trace_probes",
            Self::EagerCheckIo => "eager_check_io",
            Self::Embedded3pps => "embedded_3pps",
            Self::FullsweepAfter => "fullsweep_after",
            Self::GarbageCollection => "garbage_collection",
            Self::HaltFlushTimeout => "halt_flush_timeout",
            Self::HeapType => "heap_type",
            Self::Info => "info",
            Self::Loaded => "loaded",
            Self::MaxHeapSize => "max_heap_size",
            Self::MessageQueueData => "message_queue_data",
            Self::MinHeapSize => "min_heap_size",
            Self::MinBinVheapSize => "min_bin_vheap_size",
            Self::ModifiedTimingLevel => "modified_timing_level",
            Self::MultiScheduling => "multi_scheduling",
            Self::MultiSchedulingBlockers => "multi_scheduling_blockers",
            Self::NormalMultiSchedulingBlockers => "normal_multi_scheduling_blockers",
            Self::OsMonotonicTimeSource => "os_monotonic_time_source",
            Self::OsSystemTimeSource => "os_system_time_source",
            Self::OutstandingSystemRequestsLimit => "outstanding_system_requests_limit",
            Self::PortParallelism => "port_parallelism",
            Self::Procs => "procs",
            Self::SchedulerBindType => "scheduler_bind_type",
            Self::SchedulerBindings => "scheduler_bindings",
            Self::SchedulerId => "scheduler_id",
            Self::SequentialTracer => "sequential_tracer",
            Self::Snifs => "snifs",
            Self::SystemLogger => "system_logger",
            Self::Threads => "threads",
            Self::TolerantTimeofday => "tolerant_timeofday",
            Self::TraceControlWord => "trace_control_word",
            Self::UpdateCpuInfo => "update_cpu_info",
        }
    }

    /// The wire term for this key as an argument to `system_info/1`.
    ///
    /// Atom-keyed variants produce `Term::Atom`; parameterized variants
    /// produce a 2-tuple `{KeyAtom, ArgAtom}`.
    pub(crate) fn key_term(self) -> erly_etf::Term {
        use erly_etf::Term;
        match self {
            Self::WordsizeInternal => Term::Tuple(vec![
                Term::Atom(Atom::known("wordsize")),
                Term::Atom(Atom::known("internal")),
            ]),
            Self::WordsizeExternal => Term::Tuple(vec![
                Term::Atom(Atom::known("wordsize")),
                Term::Atom(Atom::known("external")),
            ]),
            Self::AllocatorInfo(alloc) => Term::Tuple(vec![
                Term::Atom(Atom::known("allocator")),
                Term::Atom(alloc),
            ]),
            Self::AllocatorSizes(alloc) => Term::Tuple(vec![
                Term::Atom(Atom::known("allocator_sizes")),
                Term::Atom(alloc),
            ]),
            Self::CpuTopologyVariant(v) => Term::Tuple(vec![
                Term::Atom(Atom::known("cpu_topology")),
                Term::Atom(Atom::known(v.atom_name())),
            ]),
            other => Term::Atom(Atom::known(other.atom_name())),
        }
    }
}

// ---------------------------------------------------------------------------
// StatisticsKey
// ---------------------------------------------------------------------------

/// A key for `erlang:statistics/1`.
///
/// Reference: `erts/preloaded/src/erlang.erl::statistics/1` spec,
/// lines 9372-9432.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatisticsKey {
    /// `context_switches` -- `{non_neg_integer(), 0}`.
    ContextSwitches,
    /// `exact_reductions` -- `{non_neg_integer(), non_neg_integer()}`.
    ExactReductions,
    /// `garbage_collection` -- `{non_neg_integer(), non_neg_integer(), 0}`.
    GarbageCollection,
    /// `io` -- `{{input, non_neg_integer()}, {output, non_neg_integer()}}`.
    Io,
    /// `reductions` -- `{non_neg_integer(), non_neg_integer()}`.
    Reductions,
    /// `run_queue` -- `non_neg_integer()`.
    RunQueue,
    /// `run_queue_lengths` -- `[non_neg_integer()]`.
    RunQueueLengths,
    /// `run_queue_lengths_all` -- `[non_neg_integer()]`.
    RunQueueLengthsAll,
    /// `total_active_tasks` -- `non_neg_integer()`.
    TotalActiveTasks,
    /// `total_active_tasks_all` -- `non_neg_integer()`.
    TotalActiveTasksAll,
    /// `total_run_queue_lengths` -- `non_neg_integer()`.
    TotalRunQueueLengths,
    /// `total_run_queue_lengths_all` -- `non_neg_integer()`.
    TotalRunQueueLengthsAll,
    /// `runtime` -- `{non_neg_integer(), non_neg_integer()}`.
    Runtime,
    /// `scheduler_wall_time` -- `[{pos_int(), non_neg, non_neg}] | undefined`.
    SchedulerWallTime,
    /// `scheduler_wall_time_all` -- same shape as `SchedulerWallTime`.
    SchedulerWallTimeAll,
    /// `wall_clock` -- `{non_neg_integer(), non_neg_integer()}`.
    WallClock,
    /// `active_tasks` -- `[non_neg_integer()]`.
    ActiveTasks,
    /// `active_tasks_all` -- `[non_neg_integer()]`.
    ActiveTasksAll,
    /// `microstate_accounting` -- `[#{type => atom(), id => integer(), counters => #{...}}] | undefined`.
    ///
    /// The per-thread counter map shape is rich; the `StatisticsValue::MicrostateAccounting`
    /// variant wraps the raw term. Callers decode the inner term with their
    /// preferred ETF map walker.
    MicrostateAccounting,
}

impl StatisticsKey {
    /// The atom name OTP expects.
    pub fn atom_name(self) -> &'static str {
        match self {
            Self::ContextSwitches => "context_switches",
            Self::ExactReductions => "exact_reductions",
            Self::GarbageCollection => "garbage_collection",
            Self::Io => "io",
            Self::Reductions => "reductions",
            Self::RunQueue => "run_queue",
            Self::RunQueueLengths => "run_queue_lengths",
            Self::RunQueueLengthsAll => "run_queue_lengths_all",
            Self::TotalActiveTasks => "total_active_tasks",
            Self::TotalActiveTasksAll => "total_active_tasks_all",
            Self::TotalRunQueueLengths => "total_run_queue_lengths",
            Self::TotalRunQueueLengthsAll => "total_run_queue_lengths_all",
            Self::Runtime => "runtime",
            Self::SchedulerWallTime => "scheduler_wall_time",
            Self::SchedulerWallTimeAll => "scheduler_wall_time_all",
            Self::WallClock => "wall_clock",
            Self::ActiveTasks => "active_tasks",
            Self::ActiveTasksAll => "active_tasks_all",
            Self::MicrostateAccounting => "microstate_accounting",
        }
    }
}

// ---------------------------------------------------------------------------
// MemoryType
// ---------------------------------------------------------------------------

/// A memory category for `erlang:memory/1`.
///
/// Reference: `erts/preloaded/src/erlang.erl::memory/1` spec,
/// lines 13062-13099.
///
/// The `maximum` category is omitted: it is only available on
/// instrumented ERTS builds, which production OTP does not ship.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryType {
    /// `total` -- total memory used by the node in bytes.
    Total,
    /// `processes` -- memory used by all processes.
    Processes,
    /// `processes_used` -- memory used portion for processes.
    ProcessesUsed,
    /// `system` -- memory used by the system (non-process).
    System,
    /// `atom` -- memory used by the atom table.
    Atom,
    /// `atom_used` -- used portion of the atom table memory.
    AtomUsed,
    /// `binary` -- memory used by binaries.
    Binary,
    /// `code` -- memory used by loaded code.
    Code,
    /// `ets` -- memory used by ETS tables.
    Ets,
}

impl MemoryType {
    /// The atom name OTP expects.
    pub fn atom_name(self) -> &'static str {
        match self {
            Self::Total => "total",
            Self::Processes => "processes",
            Self::ProcessesUsed => "processes_used",
            Self::System => "system",
            Self::Atom => "atom",
            Self::AtomUsed => "atom_used",
            Self::Binary => "binary",
            Self::Code => "code",
            Self::Ets => "ets",
        }
    }
}

// ---------------------------------------------------------------------------
// NodeFilter
// ---------------------------------------------------------------------------

/// Filter argument for `erlang:nodes/1,2`.
///
/// Reference: `erts/preloaded/src/erlang.erl::nodes/1,2` spec,
/// lines 11530-11639.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeFilter {
    /// `visible` -- connected nodes with published connections.
    Visible,
    /// `hidden` -- connected nodes without published connections.
    Hidden,
    /// `connected` -- `visible | hidden`.
    Connected,
    /// `this` -- the local node itself.
    This,
    /// `known` -- all known nodes including disconnected.
    Known,
    /// A disjunction of filters per `nodes/2`.
    Multi(Vec<NodeFilter>),
}

impl NodeFilter {
    /// The atom name for leaf (non-Multi) variants.
    pub fn atom_name(&self) -> Option<&'static str> {
        match self {
            Self::Visible => Some("visible"),
            Self::Hidden => Some("hidden"),
            Self::Connected => Some("connected"),
            Self::This => Some("this"),
            Self::Known => Some("known"),
            Self::Multi(_) => None,
        }
    }
}

// ---------------------------------------------------------------------------
// NodesInfoOptions
// ---------------------------------------------------------------------------

/// Options for `nodes_with_info`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NodesInfoOptions {
    /// Include the connection ID in each `NodeInfo`.
    pub connection_id: bool,
    /// Include the node type in each `NodeInfo`.
    pub node_type: bool,
}

// ---------------------------------------------------------------------------
// SystemFlag / SystemFlagPrevious
// ---------------------------------------------------------------------------

/// A typed mutating flag for `erlang:system_flag/2`.
///
/// Reference: `erts/preloaded/src/erlang.erl::system_flag/2` spec,
/// lines 9912-9975.
///
/// Includes the integer, boolean, action-atom, and `max_heap_size` map
/// arguments supported by the public OTP specification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SystemFlag {
    /// `backtrace_depth` -- set the maximum depth of call backtraces.
    BacktraceDepth(u32),
    /// `fullsweep_after` -- set the default number of GC passes before fullsweep.
    FullsweepAfter(u32),
    /// `min_heap_size` -- set the default minimum process heap size.
    MinHeapSize(u32),
    /// `min_bin_vheap_size` -- set the default minimum binary virtual heap size.
    MinBinVHeapSize(u32),
    /// `max_heap_size` -- set the default maximum process heap policy.
    MaxHeapSize(MaxHeapSize),
    /// `scheduler_wall_time` -- enable or disable scheduler wall-time tracking.
    ///
    /// Wall-time accounting is tied to the live calling process. A client
    /// that issues this flag over rpc runs it in the peer's transient rpc
    /// worker, which exits right after replying, so the accounting
    /// contribution from this caller ends with the call. Keep a long-lived
    /// peer-side owner process for measurement that must outlive it.
    SchedulerWallTime(bool),
    /// `microstate_accounting` -- enable, disable, or reset microstate accounting.
    MicrostateAccounting(MicrostateAccountingAction),
    /// `schedulers_online` -- set the number of online schedulers.
    SchedulersOnline(u32),
    /// `dirty_cpu_schedulers_online` -- set online dirty CPU schedulers.
    DirtyCpuSchedulersOnline(u32),
    /// `multi_scheduling` -- block or unblock multi-scheduling.
    ///
    /// Multi-scheduling blocks are owned by the calling process. A client
    /// that issues this flag over rpc runs it in the peer's transient rpc
    /// worker, which exits right after replying, so the block is released
    /// when that worker exits. Keep a long-lived peer-side owner process
    /// for a block that must outlive the call.
    MultiScheduling(MultiSchedulingBlockState),
    /// `outstanding_system_requests_limit` -- cap outstanding system requests.
    OutstandingSystemRequestsLimit(u32),
    /// `trace_control_word` -- set the VM-wide trace control word.
    TraceControlWord(u32),
    /// `time_offset` -- finalize the VM time offset.
    TimeOffsetFinalize,
}

impl SystemFlag {
    /// The atom name for the flag's first argument on the wire.
    pub fn flag_name(&self) -> &'static str {
        match self {
            Self::BacktraceDepth(_) => "backtrace_depth",
            Self::FullsweepAfter(_) => "fullsweep_after",
            Self::MinHeapSize(_) => "min_heap_size",
            Self::MinBinVHeapSize(_) => "min_bin_vheap_size",
            Self::MaxHeapSize(_) => "max_heap_size",
            Self::SchedulerWallTime(_) => "scheduler_wall_time",
            Self::MicrostateAccounting(_) => "microstate_accounting",
            Self::SchedulersOnline(_) => "schedulers_online",
            Self::DirtyCpuSchedulersOnline(_) => "dirty_cpu_schedulers_online",
            Self::MultiScheduling(_) => "multi_scheduling",
            Self::OutstandingSystemRequestsLimit(_) => "outstanding_system_requests_limit",
            Self::TraceControlWord(_) => "trace_control_word",
            Self::TimeOffsetFinalize => "time_offset",
        }
    }
}

/// The accepted value shapes for `system_flag(max_heap_size, Value)`.
///
/// OTP accepts either a bare size or a map. The map form can update the
/// policy booleans independently; omitted booleans retain their current
/// defaults.
///
/// Sizes are `u64`: the setter accepts native small integers well above
/// the `u32` range on 64-bit peers, and the normalized previous policy
/// the setter returns carries the same width, so restoring an observed
/// policy must not lose it to a DTO clamp.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MaxHeapSize {
    /// Set only the size, retaining the current policy booleans.
    Size(u64),
    /// Set the size and any explicitly provided policy booleans.
    Options(MaxHeapSizeOptions),
}

/// Map options accepted by `system_flag(max_heap_size, Options)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaxHeapSizeOptions {
    /// Maximum heap size in words. Zero disables the size limit.
    pub size: u64,
    /// Whether exceeding the limit kills the process.
    pub kill: Option<bool>,
    /// Whether exceeding the limit logs an error.
    pub error_logger: Option<bool>,
    /// Whether shared off-heap binaries count toward the limit.
    pub include_shared_binaries: Option<bool>,
}

impl MaxHeapSizeOptions {
    /// Create map options that update the size and retain all policy booleans.
    pub fn new(size: u64) -> Self {
        Self {
            size,
            kill: None,
            error_logger: None,
            include_shared_binaries: None,
        }
    }
}

/// The normalized previous `max_heap_size` policy returned by OTP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaxHeapSizeSettings {
    /// Previous maximum heap size in words. Zero means no size limit.
    pub size: u64,
    /// Whether the VM killed processes that exceeded the limit.
    pub kill: bool,
    /// Whether the VM logged an error when the limit was exceeded.
    pub error_logger: bool,
    /// Whether shared off-heap binaries counted toward the limit.
    pub include_shared_binaries: bool,
}

/// The action argument for `system_flag(microstate_accounting, Action)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MicrostateAccountingAction {
    /// Enable microstate accounting (`true`).
    TrueAction,
    /// Disable microstate accounting (`false`).
    FalseAction,
    /// Reset accumulated counters (`reset`).
    Reset,
}

impl MicrostateAccountingAction {
    pub(crate) fn atom_name(self) -> &'static str {
        match self {
            Self::TrueAction => "true",
            Self::FalseAction => "false",
            Self::Reset => "reset",
        }
    }
}

/// The block-state argument for `system_flag(multi_scheduling, State)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MultiSchedulingBlockState {
    /// Block all schedulers except the calling one.
    Block,
    /// Unblock a previously blocked scheduler set.
    Unblock,
    /// Block normal schedulers only.
    BlockNormal,
    /// Unblock normal schedulers.
    UnblockNormal,
}

impl MultiSchedulingBlockState {
    pub(crate) fn atom_name(self) -> &'static str {
        match self {
            Self::Block => "block",
            Self::Unblock => "unblock",
            Self::BlockNormal => "block_normal",
            Self::UnblockNormal => "unblock_normal",
        }
    }
}

/// The previous value returned by `system_flag/2`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SystemFlagPrevious {
    /// The previous value was an unsigned integer.
    UnsignedInteger(u64),
    /// The previous value was a boolean.
    Boolean(bool),
    /// The previous value was a multi-scheduling state atom.
    MultiSchedulingState(MultiSchedulingState),
    /// The previous value was a normalized `max_heap_size` policy map.
    MaxHeapSize(MaxHeapSizeSettings),
    /// The previous value was a time-offset state atom.
    TimeOffset(crate::system_info::types::TimeOffset),
}

/// The atom returned as a previous value for `multi_scheduling`.
///
/// OTP's `bif.c` returns `am_blocked_normal` for the
/// `ERTS_SCHDLR_SSPND_DONE_NMSCHED_BLOCKED` case (lines 4980-4986) and
/// at the `bif_return_trap` at line 5431. The `system_flag/2` spec at
/// `erlang.erl:9944` lists only `blocked | disabled | enabled`, but the
/// C runtime is authoritative: `blocked_normal` is a real reply atom,
/// and this enum includes it to match what OTP actually sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MultiSchedulingState {
    /// Multi-scheduling was blocked.
    Blocked,
    /// Normal multi-scheduling was blocked (`block_normal` flag action).
    BlockedNormal,
    /// Multi-scheduling was disabled (only one scheduler).
    Disabled,
    /// Multi-scheduling was enabled.
    Enabled,
}
