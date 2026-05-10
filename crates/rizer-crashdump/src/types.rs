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
