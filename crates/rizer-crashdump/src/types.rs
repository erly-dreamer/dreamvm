//! Typed projection structs and enums for crash dump sections.

/// Parsed crash dump: the top-level value returned by [`crate::from_bytes`].
#[derive(Debug)]
pub struct CrashDump<'a> {
    /// Header metadata extracted from the `=erl_crash_dump` section.
    pub header: CrashDumpHeader,
    /// Atom table from the `=atoms` section.
    pub atoms: AtomTable,
    /// Loaded-module summary from `=loaded_modules` and `=mod:Name` sections.
    pub loaded_modules: LoadedModulesSummary,
    /// Process table from all `=proc:Pid` sections.
    pub processes: ProcessSummary<'a>,
    /// Port table from all `=port:Id` sections.
    pub ports: PortSummary<'a>,
    /// ETS table summary from all `=ets:Pid` sections.
    pub ets_tables: EtsTableSummary<'a>,
    /// Distribution topology from distribution-related sections.
    pub distribution: DistributionSummary,
    /// Memory statistics from the `=memory` section.
    pub memory: MemoryInfo,
    /// Per-scheduler state from `=scheduler:N` sections.
    pub schedulers: Vec<SchedulerInfo>,
    /// Per-dirty-scheduler state from `=dirty_cpu_scheduler:N` and
    /// `=dirty_io_scheduler:N` sections.
    pub dirty_schedulers: Vec<DirtySchedulerInfo>,
    /// Dirty CPU run queue from `=dirty_cpu_run_queue`, when present.
    pub dirty_cpu_run_queue: Option<DirtyRunQueue>,
    /// Dirty IO run queue from `=dirty_io_run_queue`, when present.
    pub dirty_io_run_queue: Option<DirtyRunQueue>,
    /// Allocator instances from `=allocator:Name` sections.
    pub allocators: Vec<AllocatorInfo>,
    /// Timer entries from `=timer:Pid` sections.
    pub timers: Vec<TimerEntry>,
    /// Process stacks from `=proc_stack:Pid` sections.
    pub stacks: Vec<ProcessStack>,
    /// Anonymous-fun entries from `=fun` sections.
    pub funs: Vec<FunEntry>,
    /// Index of every `=tag` section encountered, in source order.
    pub sections: crate::index::SectionIndex<'a>,
    pub(crate) truncated: bool,
}

impl<'a> CrashDump<'a> {
    /// True when the dump lacks the canonical `=end` marker.
    ///
    /// Most real-world dumps from disk-full or out-of-memory failures
    /// lack it; consumers should not treat truncation as a hard error
    /// unless they need a specific section that did not finish writing.
    pub fn is_truncated(&self) -> bool {
        self.truncated
    }
}

/// Metadata extracted from the `=erl_crash_dump` header section.
#[derive(Debug, Clone)]
pub struct CrashDumpHeader {
    /// Creation time as the literal string the emulator wrote
    /// (e.g. "Thu Sep 25 14:23:11 2025"). Format varies across OTP
    /// versions; the parser carries it verbatim.
    pub created: String,
    /// Slogan: the reason for the crash. Verbatim from the emulator;
    /// may be operator-controlled (via `erlang:halt/1`) or system-generated.
    pub slogan: String,
    /// System version string, e.g. "Erlang/OTP 28 [erts-15.0]".
    pub system_version: String,
    /// Atom count at crash time.
    pub atom_count: u32,
    /// Thread that triggered the dump (e.g. "scheduler:1" or
    /// "ERTS_INTERNAL_THREAD").
    pub triggering_thread: String,
    /// Comma-separated list of NIF and driver names that have loaded
    /// native code, verbatim from the `Taints:` line. `None` when the
    /// line is absent (older OTP, or a node that loaded no NIFs and
    /// no native drivers). Operationally useful: a crash in a tainted
    /// node points triage at the named NIF / driver as a suspect.
    pub taints: Option<String>,
}

/// The atom table from the `=atoms` section.
#[derive(Debug, Clone, Default)]
pub struct AtomTable {
    /// Atoms in the order the emulator emitted them (atom-table index
    /// order, not declaration order).
    pub atoms: Vec<rizer_symbols::Atom>,
}

/// Summary of loaded modules from `=loaded_modules` and `=mod:Name` sections.
#[derive(Debug, Clone, Default)]
pub struct LoadedModulesSummary {
    /// One entry per loaded module.
    pub modules: Vec<LoadedModuleEntry>,
    /// Total bytes attributed to loaded code as reported by the
    /// emulator's summary line. May differ from the sum of per-module
    /// sizes due to alignment.
    pub total_bytes: u64,
}

/// A single loaded-module entry from a `=mod:Name` section.
#[derive(Debug, Clone)]
pub struct LoadedModuleEntry {
    /// The module atom.
    pub module: rizer_symbols::Atom,
    /// Bytes in the current version of the module's code.
    pub current_code_size: u64,
    /// Bytes in the old version of the module's code, when present.
    pub old_code_size: Option<u64>,
}

/// Summary of all process sections (`=proc:Pid`).
#[derive(Debug, Default)]
pub struct ProcessSummary<'a> {
    /// One entry per `=proc:Pid` section.
    pub processes: Vec<ProcessEntry<'a>>,
}

/// A monitor target extracted from a process's Link list.
///
/// OTP encodes monitors in the same `Link list` field as links.
/// `{to,<pid>,#Ref<...>}` entries become `Pid`; `{to_atom,name,#Ref<...>}`
/// entries become `Name` (the pid is unavailable without querying the live
/// node's name table).
///
/// Defined once in `rizer-symbols` per ADR 0004; re-exported here for
/// consumers of this crate.
pub use rizer_symbols::MonitorTarget;

/// Summary fields extracted from a single `=proc:Pid` section.
#[derive(Debug)]
pub struct ProcessEntry<'a> {
    /// Process identifier.
    pub pid: rizer_symbols::Pid,
    /// Registered name, when present.
    pub registered_name: Option<rizer_symbols::Atom>,
    /// Process lifecycle state.
    pub state: ProcessState,
    /// MFA the process was spawned as, when present.
    pub spawned_as: Option<MfaArgs<'a>>,
    /// Length of the process message queue at crash time.
    pub message_queue_length: u32,
    /// Total heap words (stack + heap combined) at crash time.
    pub heap_total_words: u64,
    /// Old heap words, when the process had an old heap.
    pub old_heap_words: Option<u64>,
    /// Pids this process is linked to.
    pub links: Vec<rizer_symbols::Pid>,
    /// Targets this process monitors, extracted from the `Link list` field.
    pub monitors: Vec<MonitorTarget>,
    /// Reduction count at crash time.
    pub reductions: u64,
    /// Memory consumed by this process in bytes (the emulator's `Memory:`
    /// line). `None` when the line is absent.
    pub memory_bytes: Option<u64>,
    /// Program counter, verbatim from the `Program counter:` line
    /// (e.g. `"0x... (mod:fun/arity + offset)"`).
    pub program_counter: Option<String>,
    /// Continuation pointer, verbatim from the `CP:` line.
    pub cp: Option<String>,
    /// Pid of the process that spawned this one, verbatim from the
    /// `Spawned by:` line. Carried as a string because OTP emits
    /// non-pid sentinels here for system processes (e.g. `"<>"`).
    pub spawned_by: Option<String>,
    /// Internal state, verbatim from the `Internal State:` line.
    pub internal_state: Option<String>,
    /// Unused words on the young heap (from `Heap unused:`).
    pub heap_unused: Option<u64>,
    /// Unused words on the old heap (from `OldHeap unused:`).
    pub old_heap_unused: Option<u64>,
    /// Virtual heap size for off-heap binaries (from `BinVHeap:`).
    pub bin_vheap: Option<u64>,
    /// Old virtual heap size for off-heap binaries (from `OldBinVHeap:`).
    pub old_bin_vheap: Option<u64>,
}

/// Summary of all port sections (`=port:Id`).
#[derive(Debug, Default)]
pub struct PortSummary<'a> {
    /// One entry per `=port:Id` section.
    pub ports: Vec<PortEntry<'a>>,
}

/// Summary fields extracted from a single `=port:Id` section.
#[derive(Debug)]
pub struct PortEntry<'a> {
    /// Port identifier.
    pub port: rizer_symbols::Port,
    /// Port state.
    pub state: PortState,
    /// Pid connected to this port, when present.
    pub connected_pid: Option<rizer_symbols::Pid>,
    /// Driver name or "spawn_driver" string verbatim.
    pub driver: &'a str,
    /// Pids linked to this port.
    pub links: Vec<rizer_symbols::Pid>,
}

/// Summary of all ETS table sections (`=ets:Pid`).
#[derive(Debug, Default)]
pub struct EtsTableSummary<'a> {
    /// One entry per `=ets:Pid` section.
    pub tables: Vec<EtsTableEntry<'a>>,
}

/// Summary fields extracted from a single `=ets:Pid` section.
#[derive(Debug)]
pub struct EtsTableEntry<'a> {
    /// The pid that owns the table, when applicable.
    pub owner: Option<rizer_symbols::Pid>,
    /// Named-table name if the table is registered, else None.
    pub registered_name: Option<rizer_symbols::Atom>,
    /// Table type: "set", "ordered_set", "bag", "duplicate_bag", or
    /// others surfaced verbatim.
    pub table_type: &'a str,
    /// Number of objects in the table.
    pub size: u64,
    /// Bytes consumed by the table.
    pub memory_bytes: u64,
    /// Protection level: "public", "protected", "private".
    pub protection: &'a str,
    /// Table identifier, verbatim from the `Table:` line. Either an
    /// atom name (named table) or a `#Ref<...>` reference. Carried as
    /// a string because the format mixes both shapes.
    pub table_id: Option<String>,
    /// Number of hash buckets in the table (from `Buckets:`).
    pub buckets: Option<u64>,
    /// Average chain length across all buckets (from `Chain Length Avg:`).
    pub chain_length_avg: Option<f64>,
    /// Maximum chain length (from `Chain Length Max:`).
    pub chain_length_max: Option<u64>,
    /// Minimum chain length (from `Chain Length Min:`).
    pub chain_length_min: Option<u64>,
    /// Standard deviation of chain lengths
    /// (from `Chain Length Std Dev:`).
    pub chain_length_std_dev: Option<f64>,
    /// Expected standard deviation of chain lengths
    /// (from `Chain Length Expected Std Dev:`).
    pub chain_length_expected_std_dev: Option<f64>,
    /// Whether the table is currently fixed (from `Fixed:`).
    pub fixed: Option<bool>,
    /// Whether the table uses object compression (from `Compressed:`).
    pub compressed: Option<bool>,
    /// Write-concurrency setting verbatim: `"true"`, `"false"`, or
    /// `"auto"` (from `Write Concurrency:`).
    pub write_concurrency: Option<String>,
    /// Whether read concurrency is enabled (from `Read Concurrency:`).
    pub read_concurrency: Option<bool>,
}

/// Distribution topology extracted from distribution-related sections.
#[derive(Debug, Clone, Default)]
pub struct DistributionSummary {
    /// Local node name, when distribution was active.
    pub local_node: Option<rizer_symbols::NodeName>,
    /// Visible peer nodes (`=visible_node:Name`).
    pub visible_nodes: Vec<rizer_symbols::NodeName>,
    /// Hidden peer nodes (`=hidden_node:Name`).
    pub hidden_nodes: Vec<rizer_symbols::NodeName>,
    /// Nodes reachable but not currently connected (`=not_connected:Name`).
    pub not_connected_nodes: Vec<rizer_symbols::NodeName>,
    /// Whether `=no_distribution` was emitted (node crashed without
    /// joining a cluster).
    pub no_distribution: bool,
}

/// Memory statistics from the `=memory` section.
#[derive(Debug, Clone, Default)]
pub struct MemoryInfo {
    /// Total memory in bytes.
    pub total: Option<u64>,
    /// Memory attributed to processes in bytes.
    pub processes: Option<u64>,
    /// System memory in bytes.
    pub system: Option<u64>,
    /// Memory attributed to atoms in bytes.
    pub atom: Option<u64>,
    /// Memory attributed to binary heap in bytes.
    pub binary: Option<u64>,
    /// Memory attributed to loaded code in bytes.
    pub code: Option<u64>,
    /// Memory attributed to ETS tables in bytes.
    pub ets: Option<u64>,
    /// All other memory keys not mapped to a typed field, in source order.
    pub other: Vec<(String, u64)>,
}

/// Process lifecycle state from the "State:" line of a `=proc` section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessState {
    /// Process is currently executing on a scheduler.
    Running,
    /// Process is ready to run but not yet scheduled.
    Runnable,
    /// Process is waiting in a receive or timer.
    Waiting,
    /// Process has been suspended via `erlang:suspend_process/1`.
    Suspended,
    /// Process is currently garbage collecting.
    Garbing,
    /// Process is in the exiting state.
    Exiting,
    /// Verbatim string for states the parser does not classify.
    Other(String),
}

/// Port state from the "State:" line of a `=port` section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PortState {
    /// Port is open and connected.
    Connected,
    /// Port is in the process of closing.
    Closing,
    /// Verbatim string for states the parser does not classify.
    Other(String),
}

/// Module:function/args triple as parsed from "Spawned as:" lines.
#[derive(Debug)]
pub struct MfaArgs<'a> {
    /// The module atom.
    pub module: rizer_symbols::Atom,
    /// The function atom.
    pub function: rizer_symbols::Atom,
    /// The args or arity.
    pub args: MfaArgsKind<'a>,
}

/// The args portion of a spawned-as MFA.
#[derive(Debug)]
pub enum MfaArgsKind<'a> {
    /// The emulator emitted the spawn args in source form.
    Source(&'a str),
    /// The emulator emitted only the arity.
    Arity(u8),
}

/// Scheduler state from a single `=scheduler:N` section.
///
/// Each regular (non-dirty) scheduler emits one section. Run-queue lengths
/// are captured per priority class; the current-process fields are
/// populated only when the scheduler was running a process at the time
/// the dump was taken.
#[derive(Debug, Clone)]
pub struct SchedulerInfo {
    /// Scheduler number from the section tag (e.g. `1` for `=scheduler:1`).
    pub scheduler_id: u32,
    /// Sleep info flags verbatim
    /// (e.g. `"SLEEPING | TSE_SLEEPING | WAITING"`). Empty string when
    /// the scheduler was running.
    pub sleep_info_flags: String,
    /// Aux-work flags verbatim
    /// (e.g. `"DELAYED_AW_WAKEUP | DD_THR_PRGR"`).
    pub sleep_info_aux_work: String,
    /// Current port the scheduler is handling, verbatim. `None` when
    /// the scheduler is not handling a port.
    pub current_port: Option<String>,
    /// Maximum run-queue length observed.
    pub run_queue_max_length: u32,
    /// High-priority run-queue length.
    pub run_queue_high_length: u32,
    /// Normal-priority run-queue length.
    pub run_queue_normal_length: u32,
    /// Low-priority run-queue length.
    pub run_queue_low_length: u32,
    /// Port run-queue length.
    pub run_queue_port_length: u32,
    /// Run-queue flags verbatim
    /// (e.g. `"OUT_OF_WORK | HALFTIME_OUT_OF_WORK"`).
    pub run_queue_flags: String,
    /// Process currently executing on this scheduler. `None` when the
    /// scheduler was idle.
    pub current_process: Option<rizer_symbols::Pid>,
    /// Lifecycle state of the current process, verbatim
    /// (e.g. `"Running"`).
    pub current_process_state: Option<String>,
    /// Program counter of the current process, verbatim.
    pub current_process_program_counter: Option<String>,
}

/// State of one dirty scheduler (CPU or IO) from a
/// `=dirty_cpu_scheduler:N` or `=dirty_io_scheduler:N` section.
#[derive(Debug, Clone)]
pub struct DirtySchedulerInfo {
    /// Scheduler number from the section tag.
    pub scheduler_id: u32,
    /// Whether this is a dirty CPU or dirty IO scheduler.
    pub scheduler_type: DirtySchedulerType,
    /// Sleep info flags verbatim.
    pub sleep_info_flags: String,
    /// Aux-work flags verbatim.
    pub sleep_info_aux_work: String,
    /// Process currently executing on this scheduler. `None` when idle.
    pub current_process: Option<rizer_symbols::Pid>,
}

/// Discriminator for dirty schedulers and their run queues.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DirtySchedulerType {
    /// Dirty CPU scheduler (long-running CPU-bound work).
    DirtyCpu,
    /// Dirty IO scheduler (long-running IO-bound work).
    DirtyIo,
}

/// Dirty run-queue state from `=dirty_cpu_run_queue` or
/// `=dirty_io_run_queue`.
#[derive(Debug, Clone)]
pub struct DirtyRunQueue {
    /// Whether this is the dirty CPU or dirty IO queue.
    pub queue_type: DirtySchedulerType,
    /// Maximum run-queue length observed.
    pub run_queue_max_length: u32,
    /// High-priority run-queue length.
    pub run_queue_high_length: u32,
    /// Normal-priority run-queue length.
    pub run_queue_normal_length: u32,
    /// Low-priority run-queue length.
    pub run_queue_low_length: u32,
    /// Port run-queue length.
    pub run_queue_port_length: u32,
    /// Run-queue flags verbatim.
    pub run_queue_flags: String,
}

/// Allocator instance from an `=allocator:Name` section.
///
/// The emulator emits one section per allocator instance (e.g.
/// `sys_alloc`, `temp_alloc[0]`, `binary_alloc[3]`). Allocator
/// internals vary across versions; this type carries the option,
/// version, and stat lines as `(key, value)` pairs of strings rather
/// than imposing a typed schema that would skew across OTP versions.
#[derive(Debug, Clone)]
pub struct AllocatorInfo {
    /// Allocator instance name, verbatim from the section tag id.
    pub name: String,
    /// `option Key: Value` lines as `(key, value)` pairs.
    pub options: Vec<(String, String)>,
    /// `versions:` line verbatim, when present.
    pub versions: Option<String>,
    /// Block, carrier, and call statistic lines as `(key, value)` pairs.
    pub stats: Vec<(String, String)>,
}

/// One pending timer entry from a `=timer:Pid` section.
///
/// Emitted per-process by the emulator for each pending BIF timer
/// (`erlang:send_after`, `erlang:start_timer`).
#[derive(Debug, Clone)]
pub struct TimerEntry {
    /// Process that owns the timer (the section tag id).
    pub owner: rizer_symbols::Pid,
    /// Timer message verbatim. Often a bare atom
    /// (e.g. `"refresh_timeout"`) or a tuple.
    pub message: String,
    /// Milliseconds remaining until the timer fires.
    pub time_left: u64,
}

/// Stack frames from a `=proc_stack:Pid` section.
#[derive(Debug, Clone)]
pub struct ProcessStack {
    /// Process whose stack this is.
    pub pid: rizer_symbols::Pid,
    /// Stack frames in emission order (bottom-of-stack first per OTP's
    /// `dump_proc_stack` -- see `erts/emulator/beam/erl_process_dump.c`).
    pub frames: Vec<StackFrame>,
}

/// One frame from a process stack section.
///
/// The crash dump emits each frame as `<HexAddr>:SReturn addr <HexAddr>
/// (mod:fun/arity + offset)` (or `SCall` variants). Register lines
/// (`y0:`, `y1:`, ...) interleaved with frames are skipped.
#[derive(Debug, Clone)]
pub struct StackFrame {
    /// Frame address, verbatim (e.g. `"0x00007fa9f8181f08"`).
    pub address: String,
    /// Raw return-info annotation before the parenthesised MFA
    /// (e.g. `"SReturn addr 0xF036CC40"`). `None` when the line lacks
    /// this prefix.
    pub return_info: Option<String>,
    /// `module:function/arity [+ offset]` extracted from the
    /// parenthesised portion, when present and not a sentinel like
    /// `"<terminate process normally>"`.
    pub mfa: Option<String>,
}

/// One anonymous-fun entry from a `=fun` section.
///
/// The emulator emits one section per loaded fun, with module + uniq +
/// index identifying the fun, plus addresses and a refcount for
/// diagnostics.
#[derive(Debug, Clone)]
pub struct FunEntry {
    /// Module that defined the fun.
    pub module: Option<rizer_symbols::Atom>,
    /// Uniqueness integer.
    pub uniq: Option<u64>,
    /// Function-table index.
    pub index: Option<u32>,
    /// Code address verbatim (e.g. `"0x00007f9936806d28"`).
    pub address: Option<String>,
    /// JIT-native address verbatim, when present.
    pub native_address: Option<String>,
    /// Reference count.
    pub refc: Option<u64>,
}
