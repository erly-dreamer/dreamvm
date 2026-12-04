//! Typed value shapes for the system-info BIF family.
//!
//! All types derive `Debug + Clone`. Structs that the decoder builds
//! incrementally also derive `Default`.

use erly_etf::Term;
use erly_symbols::{Atom, NodeName, Pid, Port};

// ---------------------------------------------------------------------------
// EmuFlavor / BuildKind / OS details / TimeOffset / TimeWarpMode
// ---------------------------------------------------------------------------

/// The VM execution flavor (`emu_flavor` key).
///
/// Reference: `erts/preloaded/src/erlang.erl::system_info/1`, line 10409.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmuFlavor {
    /// Standard interpreter (`emu`).
    Emu,
    /// JIT-compiled execution (`jit`).
    Jit,
}

/// The VM build kind (shared by `emu_type` and `build_type` keys).
///
/// Reference: `erts/preloaded/src/erlang.erl::system_info/1`, line 10409.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildKind {
    /// Standard optimised build (`opt`).
    Opt,
    /// Debug build (`debug`).
    Debug,
    /// gcov-instrumented build (`gcov`).
    Gcov,
    /// Valgrind-instrumented build (`valgrind`).
    Valgrind,
    /// AddressSanitizer-instrumented build (`asan`).
    Asan,
    /// gprof-instrumented build (`gprof`).
    Gprof,
    /// Lock-count build (`lcnt`).
    Lcnt,
    /// Frame-pointer build (`frmptr`).
    Frmptr,
}

/// The operating-system family in the `os_type` tuple.
///
/// ERTS defines this atom as `unix` on Unix ports and `win32` on Windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OsFamily {
    /// A Unix-family operating system.
    Unix,
    /// A Windows operating system.
    Win32,
}

/// The operating-system classification returned for `os_type`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OsType {
    /// The broad ERTS operating-system family.
    pub family: OsFamily,
    /// The platform name, such as `linux`, `darwin`, or `nt`.
    pub name: Atom,
}

/// The numeric operating-system version returned for `os_version`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OsVersion {
    /// Major version component.
    pub major: u64,
    /// Minor version component.
    pub minor: u64,
    /// Build or release component.
    pub release: u64,
}

/// The native byte order returned for `endian`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Endianness {
    /// Most-significant byte first (`big`).
    Big,
    /// Least-significant byte first (`little`).
    Little,
}

/// The time-offset state (`time_offset` key).
///
/// Reference: `erts/preloaded/src/erlang.erl::system_info/1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeOffset {
    /// Time offset is preliminary (single-time-warp mode only).
    Preliminary,
    /// Time offset is final.
    Final,
    /// Time offset is volatile (multi-time-warp mode).
    Volatile,
}

/// The time-warp mode (`time_warp_mode` key).
///
/// Reference: `erts/preloaded/src/erlang.erl::system_info/1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeWarpMode {
    /// No time warp; monotonic time stalls.
    NoTimeWarp,
    /// Single time warp; time offset set once at end of erlang startup.
    SingleTimeWarp,
    /// Multi time warp; time offset updated continuously.
    MultiTimeWarp,
}

// ---------------------------------------------------------------------------
// SystemInfoValue
// ---------------------------------------------------------------------------

/// The typed value returned by `erlang:system_info/1` for one key.
#[derive(Debug, Clone, PartialEq)]
pub enum SystemInfoValue {
    /// A string value (`system_version`, `otp_release`, `version`, etc.).
    String(String),
    /// A signed integer value (`creation`, `start_time`).
    Integer(i64),
    /// An unsigned integer value (counts, limits, sizes).
    UnsignedInteger(u64),
    /// A boolean value (`smp_support`, `time_correction`, etc.).
    Boolean(bool),
    /// The VM execution flavor (`emu_flavor`).
    EmuFlavor(EmuFlavor),
    /// The VM build kind (`emu_type` or `build_type`).
    BuildKind(BuildKind),
    /// The operating-system classification (`os_type`).
    OsType(OsType),
    /// The numeric operating-system version (`os_version`).
    OsVersion(OsVersion),
    /// The native byte order (`endian`).
    Endianness(Endianness),
    /// Logical processor count -- `None` when the BIF returns `unknown`.
    LogicalProcessors(Option<u32>),
    /// The current time-offset state (`time_offset`).
    TimeOffset(TimeOffset),
    /// The configured time-warp mode (`time_warp_mode`).
    TimeWarpMode(TimeWarpMode),
    /// A list of heap sizes (`heap_sizes`).
    HeapSizes(Vec<u64>),
    /// Statically linked NIF functions (`snifs`).
    Snifs(Vec<Snif>),
    /// The current system sequential tracer (`sequential_tracer`).
    SequentialTracer(SequentialTracer),
    /// `cpu_quota` -- `pos_integer() | unknown`. `None` when the BIF returns `unknown`.
    CpuQuota(Option<u32>),
    /// `delayed_node_table_gc` -- `infinity | non_neg_integer()`. `None` when `infinity`.
    DelayedNodeTableGc(Option<u64>),
    /// `dynamic_trace` -- `none | dtrace | systemtap`.
    DynamicTrace(DynamicTrace),
    /// `multi_scheduling` -- `disabled | blocked | blocked_normal | enabled`.
    MultiScheduling(MultiSchedulingStatus),
    /// `tolerant_timeofday` -- `enabled | disabled`.
    TolerantTimeofday(bool),
    /// `update_cpu_info` -- `changed | unchanged`.
    UpdateCpuInfo(bool),
    /// `system_logger` -- `logger | undefined | pid()`.
    SystemLogger(SystemLogger),
    /// `halt_flush_timeout` -- `non_neg_integer() | infinity`. `None` when `infinity`.
    HaltFlushTimeout(Option<u64>),
    /// Opaque pass-through for keys whose typed sub-shape is complex enough to
    /// warrant a dedicated caller-side decoder (e.g. `cpu_topology`,
    /// `allocator`, `check_io`, `dist_ctrl`).
    ///
    /// The raw term is passed through untyped; callers decode the
    /// sub-shape themselves with their preferred ETF walker.
    OpaqueTerm(Term),
}

/// A statically linked NIF reported by `erlang:system_info(snifs)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snif {
    /// Module containing the NIF.
    pub module: Atom,
    /// Function name.
    pub function: Atom,
    /// Function arity.
    pub arity: u32,
}

/// The tracer reported by `erlang:system_info(sequential_tracer)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SequentialTracer {
    /// Sequential tracing is disabled (`false`).
    Disabled,
    /// A process receives sequential trace messages.
    Pid(Pid),
    /// A port receives sequential trace messages.
    Port(Port),
    /// A loaded tracer module receives sequential trace messages. OTP
    /// reports the `{Module, State}` pair that `seq_trace:set_system_tracer/1`
    /// accepted; `state` is the opaque module state carried verbatim.
    TracerModule {
        /// The tracer module.
        module: Atom,
        /// The opaque tracer state reported alongside the module.
        state: Term,
    },
}

/// The dynamic-tracing backend (`dynamic_trace` key).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DynamicTrace {
    /// No dynamic tracing compiled in.
    None,
    /// DTrace backend.
    DTrace,
    /// SystemTap backend.
    SystemTap,
    /// LTTng backend. Available when OTP is configured with
    /// `--with-dynamic-trace=lttng`.
    Lttng,
}

/// The multi-scheduling state (`multi_scheduling` key).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MultiSchedulingStatus {
    /// Only one scheduler is available; multi-scheduling is disabled.
    Disabled,
    /// Multi-scheduling is blocked by at least one process.
    Blocked,
    /// Normal multi-scheduling is blocked.
    BlockedNormal,
    /// Multi-scheduling is running normally.
    Enabled,
}

/// The system logger (`system_logger` key).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SystemLogger {
    /// The `logger` process (default OTP logger).
    Logger,
    /// Logging is disabled (`undefined`).
    Undefined,
    /// An explicit logger pid.
    Pid(erly_symbols::Pid),
}

// ---------------------------------------------------------------------------
// SystemInfo
// ---------------------------------------------------------------------------

/// Assembled output from multiple `system_info` calls.
///
/// Every field is `Option<TypedShape>`. `None` means the key was not
/// queried (via `system_info_many`). `Some(v)` means the key was queried
/// and decoded successfully.
///
/// `logical_processors*` use `Option<Option<u32>>` to distinguish
/// "not queried" (`None`) from "queried and the BIF returned `unknown`"
/// (`Some(None)`) -- the BIF returns the literal atom `unknown` on
/// platforms where the count is unavailable.
#[derive(Debug, Clone, Default)]
pub struct SystemInfo {
    /// `system_version`.
    pub system_version: Option<String>,
    /// `otp_release`.
    pub otp_release: Option<String>,
    /// `version` (ERTS version).
    pub version: Option<String>,
    /// `system_architecture`.
    pub system_architecture: Option<String>,
    /// `machine`.
    pub machine: Option<String>,
    /// `driver_version`.
    pub driver_version: Option<String>,
    /// `nif_version`.
    pub nif_version: Option<String>,
    /// `emu_flavor`.
    pub emu_flavor: Option<EmuFlavor>,
    /// `emu_type`.
    pub emu_type: Option<BuildKind>,
    /// `build_type`.
    pub build_type: Option<BuildKind>,
    /// `compat_rel`.
    pub compat_rel: Option<u64>,
    /// `os_type`.
    pub os_type: Option<OsType>,
    /// `os_version`.
    pub os_version: Option<OsVersion>,
    /// `endian`.
    pub endianness: Option<Endianness>,
    /// `break_ignored`.
    pub break_ignored: Option<bool>,

    /// `process_count`.
    pub process_count: Option<u64>,
    /// `process_limit`.
    pub process_limit: Option<u64>,
    /// `port_count`.
    pub port_count: Option<u64>,
    /// `port_limit`.
    pub port_limit: Option<u64>,
    /// `atom_count`.
    pub atom_count: Option<u64>,
    /// `atom_limit`.
    pub atom_limit: Option<u64>,
    /// `ets_count`.
    pub ets_count: Option<u64>,
    /// `ets_limit`.
    pub ets_limit: Option<u64>,
    /// `ets_realloc_moves`.
    pub ets_realloc_moves: Option<bool>,
    /// `ets_always_compress`.
    pub ets_always_compress: Option<bool>,

    /// `schedulers`.
    pub schedulers: Option<u64>,
    /// `schedulers_online`.
    pub schedulers_online: Option<u64>,
    /// `logical_processors`: `None` = not queried; `Some(None)` = `unknown`.
    pub logical_processors: Option<Option<u32>>,
    /// `logical_processors_online`: `None` = not queried; `Some(None)` = `unknown`.
    pub logical_processors_online: Option<Option<u32>>,
    /// `logical_processors_available`: `None` = not queried; `Some(None)` = `unknown`.
    pub logical_processors_available: Option<Option<u32>>,
    /// `dirty_cpu_schedulers`.
    pub dirty_cpu_schedulers: Option<u64>,
    /// `dirty_cpu_schedulers_online`.
    pub dirty_cpu_schedulers_online: Option<u64>,
    /// `dirty_io_schedulers`.
    pub dirty_io_schedulers: Option<u64>,
    /// `smp_support`.
    pub smp_support: Option<bool>,

    /// `wordsize` (4 or 8 bytes).
    pub wordsize: Option<u64>,
    /// `heap_sizes`.
    pub heap_sizes: Option<Vec<u64>>,
    /// `creation`.
    pub creation: Option<i64>,

    /// `start_time`.
    pub start_time: Option<i64>,
    /// `end_time`.
    pub end_time: Option<u64>,
    /// `time_correction`.
    pub time_correction: Option<bool>,
    /// `time_offset`.
    pub time_offset: Option<TimeOffset>,
    /// `time_warp_mode`.
    pub time_warp_mode: Option<TimeWarpMode>,

    /// `async_dist` (OTP 25.3+).
    pub async_dist: Option<bool>,
    /// `kernel_poll`.
    pub kernel_poll: Option<bool>,
    /// `debug_compiled`.
    pub debug_compiled: Option<bool>,
    /// `thread_pool_size`.
    pub thread_pool_size: Option<u64>,

    // ----- Newly-widened keys -----
    /// `cpu_quota`: `None` = not queried; `Some(None)` = BIF returned `unknown`.
    pub cpu_quota: Option<Option<u32>>,
    /// `delayed_node_table_gc`: `None` = not queried; `Some(None)` = `infinity`.
    pub delayed_node_table_gc: Option<Option<u64>>,
    /// `dist_buf_busy_limit`.
    pub dist_buf_busy_limit: Option<u64>,
    /// `dynamic_trace`.
    pub dynamic_trace: Option<DynamicTrace>,
    /// `dynamic_trace_probes`.
    pub dynamic_trace_probes: Option<bool>,
    /// `eager_check_io`.
    pub eager_check_io: Option<bool>,
    /// `multi_scheduling`.
    pub multi_scheduling: Option<MultiSchedulingStatus>,
    /// `outstanding_system_requests_limit`.
    pub outstanding_system_requests_limit: Option<u64>,
    /// `port_parallelism`.
    pub port_parallelism: Option<bool>,
    /// `scheduler_id` (current scheduler; value is per-call).
    pub scheduler_id: Option<u64>,
    /// `sequential_tracer`.
    pub sequential_tracer: Option<SequentialTracer>,
    /// `snifs`.
    pub snifs: Option<Vec<Snif>>,
    /// `system_logger`.
    pub system_logger: Option<SystemLogger>,
    /// `threads`.
    pub threads: Option<bool>,
    /// `tolerant_timeofday`.
    pub tolerant_timeofday: Option<bool>,
    /// `trace_control_word`.
    pub trace_control_word: Option<u64>,
    /// `update_cpu_info`.
    pub update_cpu_info: Option<bool>,
    /// `halt_flush_timeout`: `None` = not queried; `Some(None)` = `infinity`.
    pub halt_flush_timeout: Option<Option<u64>>,
}

// ---------------------------------------------------------------------------
// StatisticsValue / SchedulerWallTime
// ---------------------------------------------------------------------------

/// A per-scheduler wall-time sample from `erlang:statistics(scheduler_wall_time)`.
///
/// Reference: `erts/preloaded/src/erlang.erl::statistics/1` spec, lines 9372-9432.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchedulerWallTime {
    /// Scheduler identifier (1-based).
    pub scheduler_id: u64,
    /// Time the scheduler was active (arbitrary monotonic unit).
    pub active_time: u64,
    /// Total elapsed time (arbitrary monotonic unit; active_time <= total_time).
    pub total_time: u64,
}

/// The typed value returned by `erlang:statistics/1` for one key.
///
/// Reference: `erts/preloaded/src/erlang.erl::statistics/1` spec, lines 9372-9432.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatisticsValue {
    /// A single non-negative integer (e.g. `run_queue`, `total_active_tasks`).
    Integer(u64),
    /// A `{Total, SinceLastCall}` pair (`runtime`, `wall_clock`,
    /// `reductions`, `exact_reductions`). `context_switches` decodes to
    /// `Pair(count, 0)`: its second slot is a reserved zero.
    Pair(u64, u64),
    /// Garbage collection statistics: `{NumberGCs, WordsReclaimed, 0}`.
    GarbageCollection {
        /// Total number of GC runs.
        number_gcs: u64,
        /// Total words reclaimed.
        words_reclaimed: u64,
    },
    /// I/O statistics: `{{input, Bytes}, {output, Bytes}}`.
    Io {
        /// Bytes received.
        input: u64,
        /// Bytes sent.
        output: u64,
    },
    /// A list of non-negative integers (e.g. `run_queue_lengths`,
    /// `active_tasks`, etc.).
    IntegerList(Vec<u64>),
    /// Per-scheduler wall-time list.
    ///
    /// `None` = the BIF returned the atom `undefined` (tracking not enabled).
    /// `Some(vec)` = a list of per-scheduler samples.
    SchedulerWallTime(Option<Vec<SchedulerWallTime>>),
    /// Microstate accounting data (`microstate_accounting`).
    ///
    /// OTP returns `[#{type => atom(), id => integer(), counters => #{...}}]`
    /// or `undefined` when not enabled. The per-thread counter map shape is
    /// rich; this variant wraps the raw term and callers decode the inner
    /// structure with their preferred ETF map walker.
    MicrostateAccounting(Option<erly_etf::Term>),
}

// ---------------------------------------------------------------------------
// MemorySnapshot
// ---------------------------------------------------------------------------

/// Memory snapshot from `erlang:memory/0`.
///
/// All values are in bytes. Every field is `Option<u64>`: a category the
/// reply omits leaves its field `None`, because the parser tolerates
/// partial replies instead of rejecting them. Unknown keys from newer OTP
/// are silently ignored.
///
/// Reference: `erts/preloaded/src/erlang.erl::memory/0` spec, lines 13018-13035.
#[derive(Debug, Clone, Default)]
pub struct MemorySnapshot {
    /// `total` -- total memory used by the node.
    pub total: Option<u64>,
    /// `processes` -- memory used by processes.
    pub processes: Option<u64>,
    /// `processes_used` -- used portion of process memory.
    pub processes_used: Option<u64>,
    /// `system` -- memory used by the system (non-process).
    pub system: Option<u64>,
    /// `atom` -- memory used by the atom table.
    pub atom: Option<u64>,
    /// `atom_used` -- used portion of atom-table memory.
    pub atom_used: Option<u64>,
    /// `binary` -- memory used by binaries.
    pub binary: Option<u64>,
    /// `code` -- memory used by loaded code.
    pub code: Option<u64>,
    /// `ets` -- memory used by ETS tables.
    pub ets: Option<u64>,
}

// ---------------------------------------------------------------------------
// NodeTypeInfo / NodeInfo
// ---------------------------------------------------------------------------

/// The `node_type` tag from a `nodes_with_info` reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeTypeInfo {
    /// A visible (published) connection.
    Visible,
    /// A hidden (non-published) connection.
    Hidden,
    /// The local node itself.
    This,
    /// A known-but-disconnected node.
    Known,
}

/// A node entry from `nodes_with_info`.
///
/// `connection_id` and `node_type` are `Option<Option<_>>` because each
/// may be absent from the query (`None`: not requested via
/// `NodesInfoOptions`) or present but `undefined` (`Some(None)`: the BIF
/// returns `undefined` for the local node and for known or pending
/// disconnected entries' connection IDs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeInfo {
    /// The node name.
    pub name: NodeName,
    /// Connection ID from the dist layer.
    /// `None` = not requested; `Some(None)` = BIF returned `undefined`.
    ///
    /// The decoder accepts any integer that fits `i64`. That is a
    /// deliberate superset of what the pinned OTP producers emit
    /// (positive integers in a fixed-width storage range, with the
    /// public spec declaring only `integer()`), so non-OTP or
    /// forward-compatible peers still decode.
    pub connection_id: Option<Option<i64>>,
    /// Node type classification.
    /// `None` = not requested.
    pub node_type: Option<NodeTypeInfo>,
}
