//! Key and flag enums for the system-info BIF family.
//!
//! Closed sets at v0.1. `Custom(Atom)` escape hatches are deferred per
//! the scope doc -- each long-tail key warrants its own typed shape.

use rizer_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

pub(crate) fn known_atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("statically-known atom fits the OTP cap")
}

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
/// The set is closed at v0.1; the long-tail keys (`allocator`,
/// `cpu_topology`, `dist_ctrl`, `procs`, etc.) are deferred -- each has
/// a non-trivial reply shape worth typing properly when a consumer surfaces.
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
    /// `emu_type` -- `opt | debug | gcov | valgrind | gprof | lcnt | frmptr`.
    EmuType,
    /// `build_type` -- same atom set as `EmuType`.
    BuildType,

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
    /// `OpaqueTerm`; nested proplist shape deferred.
    Allocator,
    /// `{allocator, Alloc}` -- per-instance allocator info. Decoded as
    /// `OpaqueTerm`; allocator sub-shape is consumer-specific.
    ///
    /// Reference: `erlang.erl:10419`; C handler `erl_bif_info.c:2528-2537`.
    AllocatorInfo(rizer_symbols::Atom),
    /// `{allocator_sizes, Alloc}` -- per-allocator size breakdown. Decoded as
    /// `OpaqueTerm`; no atom-only equivalent exists for this key.
    ///
    /// Reference: `erlang.erl:10423`; C handler `erl_bif_info.c:2508-2518`.
    AllocatorSizes(rizer_symbols::Atom),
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
    /// All v0.1-supported keys, in a stable order.
    ///
    /// This is the authoritative source for "every `system_info` key
    /// the codec knows about". Consumers wanting to query the full
    /// surface delegate here so that adding a new variant flows
    /// through automatically.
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
        Self::ProcessCount,
        Self::ProcessLimit,
        Self::PortCount,
        Self::PortLimit,
        Self::AtomCount,
        Self::AtomLimit,
        Self::EtsCount,
        Self::EtsLimit,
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
        Self::SystemLogger,
        Self::Threads,
        Self::TolerantTimeofday,
        Self::TraceControlWord,
        Self::UpdateCpuInfo,
    ];

    /// The atom name OTP expects for this key.
    ///
    /// Only valid for atom-keyed variants (all of `ALL`). Parameterized
    /// variants (`WordsizeInternal`, `WordsizeExternal`, `AllocatorInfo`,
    /// `AllocatorSizes`, `CpuTopologyVariant`) encode as 2-tuples; use
    /// `key_term` for encoding.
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
            Self::ProcessCount => "process_count",
            Self::ProcessLimit => "process_limit",
            Self::PortCount => "port_count",
            Self::PortLimit => "port_limit",
            Self::AtomCount => "atom_count",
            Self::AtomLimit => "atom_limit",
            Self::EtsCount => "ets_count",
            Self::EtsLimit => "ets_limit",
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
                panic!("WordsizeInternal/WordsizeExternal are tuple-form keys; use key_term()")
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
                    "AllocatorInfo/AllocatorSizes/CpuTopologyVariant are tuple-form keys; use key_term()"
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
    pub(crate) fn key_term(self) -> rizer_etf::Term {
        use rizer_etf::Term;
        match self {
            Self::WordsizeInternal => Term::Tuple(vec![
                Term::Atom(known_atom("wordsize")),
                Term::Atom(known_atom("internal")),
            ]),
            Self::WordsizeExternal => Term::Tuple(vec![
                Term::Atom(known_atom("wordsize")),
                Term::Atom(known_atom("external")),
            ]),
            Self::AllocatorInfo(alloc) => {
                Term::Tuple(vec![Term::Atom(known_atom("allocator")), Term::Atom(alloc)])
            }
            Self::AllocatorSizes(alloc) => Term::Tuple(vec![
                Term::Atom(known_atom("allocator_sizes")),
                Term::Atom(alloc),
            ]),
            Self::CpuTopologyVariant(v) => Term::Tuple(vec![
                Term::Atom(known_atom("cpu_topology")),
                Term::Atom(known_atom(v.atom_name())),
            ]),
            other => Term::Atom(known_atom(other.atom_name())),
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
    /// variant wraps the raw term. Consumers decode the inner term with their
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
/// `maximum` is out of scope: it requires an instrumented ERTS build
/// that production OTP does not ship.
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
/// Closed at v0.1: only the ergonomic subset of flags is exposed.
/// The long-tail flags (`cpu_topology`, `erts_alloc`, `time_offset`, etc.)
/// are deferred -- each has a special argument shape. See the scope doc
/// *Deferred* section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SystemFlag {
    /// `backtrace_depth` -- set the maximum depth of call backtraces.
    BacktraceDepth(u32),
    /// `fullsweep_after` -- set the default number of GC passes before fullsweep.
    FullsweepAfter(u32),
    /// `scheduler_wall_time` -- enable or disable scheduler wall-time tracking.
    SchedulerWallTime(bool),
    /// `microstate_accounting` -- enable, disable, or reset microstate accounting.
    MicrostateAccounting(MicrostateAccountingAction),
    /// `schedulers_online` -- set the number of online schedulers.
    SchedulersOnline(u32),
    /// `dirty_cpu_schedulers_online` -- set online dirty CPU schedulers.
    DirtyCpuSchedulersOnline(u32),
    /// `multi_scheduling` -- block or unblock multi-scheduling.
    MultiScheduling(MultiSchedulingBlockState),
    /// `outstanding_system_requests_limit` -- cap outstanding system requests.
    OutstandingSystemRequestsLimit(u32),
}

impl SystemFlag {
    /// The atom name for the flag's first argument on the wire.
    pub fn flag_name(&self) -> &'static str {
        match self {
            Self::BacktraceDepth(_) => "backtrace_depth",
            Self::FullsweepAfter(_) => "fullsweep_after",
            Self::SchedulerWallTime(_) => "scheduler_wall_time",
            Self::MicrostateAccounting(_) => "microstate_accounting",
            Self::SchedulersOnline(_) => "schedulers_online",
            Self::DirtyCpuSchedulersOnline(_) => "dirty_cpu_schedulers_online",
            Self::MultiScheduling(_) => "multi_scheduling",
            Self::OutstandingSystemRequestsLimit(_) => "outstanding_system_requests_limit",
        }
    }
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
    UnsignedInteger(u32),
    /// The previous value was a boolean.
    Boolean(bool),
    /// The previous value was a multi-scheduling state atom.
    MultiSchedulingState(MultiSchedulingState),
}

/// The atom returned as a previous value for `multi_scheduling`.
///
/// OTP's `bif.c` returns `am_blocked_normal` for the
/// `ERTS_SCHDLR_SSPND_DONE_NMSCHED_BLOCKED` case (lines 4980-4986) and
/// at the `bif_return_trap` at line 5431. The `system_flag/2` spec at
/// `erlang.erl:9944` lists only `blocked | disabled | enabled`, but the C
/// runtime is authoritative: `blocked_normal` is a real reply atom.
/// `MultiSchedulingStatus` (the `system_info(multi_scheduling)` path) has
/// always included `BlockedNormal`; this enum now mirrors it correctly.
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
