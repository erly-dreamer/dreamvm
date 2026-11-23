//! DREAM's structured crashdump model, encoders, and reader.
//!
//! [`CrashDump`] can be serialized to versioned CBOR for `dreamvm crashdump`,
//! or mapped to OTP-shaped text through `erly-crashdump-encode`. Composition
//! roots populate the model from live snapshots owned by the scheduler,
//! process table, code server, ETS, ports, distribution, memory counters, and
//! logging backend. Unavailable data stays absent or empty.
//!
//! ## Schema versioning
//!
//! Every dump carries a magic tag ([`CRASHDUMP_MAGIC`]) and a schema version
//! ([`CRASHDUMP_VERSION`]). [`read_crashdump`] rejects a dump whose magic does
//! not match (not a DREAM crashdump) or whose version it does not understand
//! (forward-incompatible). Bumping the schema in a breaking way bumps the
//! version; the reader's accepted-version check is the single gate.

use std::io::{Read, Write};
use std::str::FromStr;

use erly_crashdump::{
    CrashDumpHeader, DistributionSummary, EtsTableEntry, LoadedModuleEntry, LoadedModulesSummary,
    MemoryInfo, MfaArgs, MfaArgsKind, PortEntry, PortFlag, PortState, ProcessEntry, ProcessState,
    SchedulerInfo as ErlySchedulerInfo,
};
use erly_symbols::{Atom, NodeName, Pid, Port};
use serde::{Deserialize, Serialize};

use crate::event::LogEvent;
use crate::level::Level;

/// The magic tag identifying a DREAM CBOR crashdump. Lets the reader reject a
/// file that is not a DREAM crashdump before attempting to interpret it.
pub const CRASHDUMP_MAGIC: &str = "DREAMVM_CRASHDUMP";

/// The current crashdump schema version. The reader accepts dumps at this
/// version; a higher version is rejected as forward-incompatible.
pub const CRASHDUMP_VERSION: u32 = 1;

/// Errors from reading a crashdump back from CBOR.
#[derive(Debug)]
pub enum CrashDumpError {
    /// The CBOR bytes could not be deserialised into a [`CrashDump`].
    Decode(String),
    /// The bytes decoded but the magic tag is not [`CRASHDUMP_MAGIC`]; the
    /// file is not a DREAM crashdump.
    BadMagic {
        /// The magic tag actually found in the decoded bytes.
        found: String,
    },
    /// The schema version is newer than this build understands
    /// ([`CRASHDUMP_VERSION`]).
    UnsupportedVersion {
        /// The schema version found in the dump.
        found: u32,
        /// The highest schema version this build supports.
        supported: u32,
    },
}

impl std::fmt::Display for CrashDumpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CrashDumpError::Decode(e) => write!(f, "crashdump decode failed: {e}"),
            CrashDumpError::BadMagic { found } => {
                write!(f, "not a DREAM crashdump: magic tag {found:?}")
            }
            CrashDumpError::UnsupportedVersion { found, supported } => write!(
                f,
                "unsupported crashdump schema version {found} (this build supports up to {supported})"
            ),
        }
    }
}

impl std::error::Error for CrashDumpError {}

/// A structured snapshot of VM state at the moment of a fatal fault.
///
/// Mirrors the section set of an OTP `erl_crash.dump`: general info (slogan,
/// time, version, atom count), schedulers, processes, loaded modules, ETS
/// tables, and distribution. The shapes are DREAM-native (CBOR/serde, not OTP
/// text), but the field semantics follow OTP so the dump reads familiarly.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CrashDump {
    /// Magic tag; always [`CRASHDUMP_MAGIC`] for a DREAM crashdump.
    pub magic: String,
    /// Schema version; [`CRASHDUMP_VERSION`] at write time.
    pub version: u32,
    /// The crash reason / slogan.
    ///
    /// OTP `Slogan: <reason>`: for an explicit `erlang:halt/1` it is the halt
    /// string, otherwise an emulator/kernel-generated description.
    pub slogan: String,
    /// ISO-8601-ish creation timestamp of the dump (caller-supplied; this
    /// crate does not reach for a clock so the value is reproducible in tests
    /// and chosen by the capture site).
    ///
    /// OTP "The creation time for the dump".
    pub created: String,
    /// The DREAM/system version string of the node that dumped.
    ///
    /// OTP "The system version of the node".
    pub system_version: String,
    /// The thread that initiated capture, using OTP's `Calling Thread` value.
    ///
    /// Scheduler-owned captures use `scheduler:N`. Captures made before a
    /// scheduler is available may use the host thread name or leave this
    /// absent. The text encoder renders an absent value as `unknown`; it never
    /// invents a scheduler number.
    #[serde(default)]
    pub triggering_thread: Option<String>,
    /// The number of atoms interned at dump time, when captured.
    ///
    /// OTP `Atoms: <number>`. Absent (serialized as null) when the capture site
    /// cannot obtain it.
    pub atom_count: Option<u64>,
    /// The atom-table names interned at dump time, in that VM's admission
    /// order.
    ///
    /// OTP's `=atoms` section body, one name per line
    /// (`erl_crash_dump.c`'s `dump_atoms`). `crashdump_viewer`'s atom page
    /// reads it. Empty when the capture site could not reach the atom table.
    #[serde(default)]
    pub atoms: Vec<String>,
    /// Node / distribution info, if the node was alive.
    ///
    /// OTP "Distribution Information". `None` mirrors OTP's `no_distribution`
    /// when the node was not distributed.
    pub node: Option<NodeInfo>,
    /// Per-scheduler snapshot.
    ///
    /// OTP "Scheduler Information" `=scheduler:id`. Empty when scheduler state
    /// was not captured.
    #[serde(default)]
    pub schedulers: Vec<SchedulerInfo>,
    /// Per-process snapshot.
    ///
    /// OTP "Process Information" `=proc:<pid>`. Empty when process state was
    /// not captured.
    #[serde(default)]
    pub processes: Vec<ProcessInfo>,
    /// Loaded-module summary.
    ///
    /// OTP "Loaded Module Information" `=mod:<module_name>`. Empty when module
    /// state was not captured.
    #[serde(default)]
    pub modules: Vec<ModuleInfo>,
    /// ETS table summary.
    ///
    /// OTP "ETS Tables" `=ets:<owner>`. Empty when ETS state was not captured.
    #[serde(default)]
    pub ets_tables: Vec<EtsTableInfo>,
    /// Per-port snapshot.
    ///
    /// OTP `=port:<Id>` blocks. Empty when port state was not captured.
    #[serde(default)]
    pub ports: Vec<PortInfo>,
    /// VM memory totals.
    ///
    /// OTP `=memory` section. A populated value carries only the keys DREAM
    /// tracks (see [`MemoryStats`]).
    pub memory: Option<MemoryStats>,
    /// The tail of the in-memory log ring buffer.
    ///
    /// Captured from an explicit [`crate::Backend`]. This is a DREAM-specific
    /// section; OTP's text crashdump has no direct equivalent.
    #[serde(default)]
    pub recent_log: Vec<LogEntry>,
    /// The native build manifest.
    ///
    /// A DREAM-native section containing the same application and native-crate
    /// provenance exposed by `dreamvm:build_info/0`.
    #[serde(default)]
    pub build_info: Option<BuildInfoSection>,
    /// Epistemic trust preface (`live_two_pass | crash_frozen_atomic | sim_deterministic`),
    /// tier (`summary | section | full`), `FlightRing` coverage bounds, and truncation totals.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preface: Option<SnapshotPreface>,
    /// Coherent events from per-scheduler `FlightRing`s.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub flight_ring: Vec<FlightEventEntry>,
    /// Per-actor 4-bucket wall/virtual wait profiles (`executing`, `run_queue_wait`,
    /// `receive_wait`, `trap_offload_wait`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wait_profiles: Vec<WaitProfileEntry>,
    /// Crash-frozen `IncidentId(u64)` bundles (`dreamvm:incident_info/1`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub incidents: Vec<IncidentEntry>,
    /// Native Rust process attribution, `#[derive(Inspect)]` states, and panic backtraces.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub native_actors: Vec<NativeActorEntry>,
    /// Tail-call-preserving `ShadowRing` stack frames (`DBG-2`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shadow_stacks: Vec<ShadowStackEntry>,
    /// Explicit `{dreamvm_truncated, Reason, OmittedBytes}` markers emitted during capture.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub truncations: Vec<TruncationMarker>,
    /// Optional sandboxed-isolate forensic section (`ISO-1`), partitioned strictly to the
    /// owning isolate and redacting heap/stack/dictionary/mailbox details to `"<redacted>"`
    /// for processes with `process_flag(sensitive, true)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolate_forensics: Option<IsolateForensicsSection>,
}

/// Partitioned forensic metadata for a single process in an isolate crashdump (`ISO-1`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IsolateProcessForensics {
    /// Process identifier string (`<0.N.0>`).
    pub pid: String,
    /// `true` when `process_flag(sensitive, true)` suppressed stack, dictionary, and mailbox contents.
    pub sensitive_redacted: bool,
    /// Rendered call stack or `"<redacted>"`.
    pub stack_dump: String,
    /// Rendered process dictionary or `"<redacted>"`.
    pub dictionary_dump: String,
    /// Rendered unread mailbox summary or `"<redacted>"`.
    pub messages_dump: String,
}

/// Isolate-partitioned forensic summary embedded in [`CrashDump`] (`ISO-1`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IsolateForensicsSection {
    /// Numeric `IsolateId` when captured from a `VmProfile::SandboxedIsolate`.
    pub isolate_id: Option<u64>,
    /// Shared `FrozenAtomBase` count (`0..N_frozen`).
    pub frozen_atom_count: usize,
    /// Private delta atoms (`N_frozen..`) interned by this isolate.
    #[serde(default)]
    pub delta_atoms: Vec<String>,
    /// Per-process forensic dumps with `sensitive` redaction applied.
    #[serde(default)]
    pub processes: Vec<IsolateProcessForensics>,
}

impl CrashDump {
    /// Construct a crashdump with the current magic + version and the supplied
    /// general-information fields, all sections empty.
    ///
    /// Capture sites populate the sections they can observe. This constructor
    /// stamps the self-describing header so callers cannot forget the
    /// magic/version.
    pub fn new(
        slogan: impl Into<String>,
        created: impl Into<String>,
        system_version: impl Into<String>,
    ) -> Self {
        CrashDump {
            magic: CRASHDUMP_MAGIC.to_string(),
            version: CRASHDUMP_VERSION,
            slogan: slogan.into(),
            created: created.into(),
            system_version: system_version.into(),
            triggering_thread: None,
            atom_count: None,
            atoms: Vec::new(),
            node: None,
            schedulers: Vec::new(),
            processes: Vec::new(),
            modules: Vec::new(),
            ets_tables: Vec::new(),
            ports: Vec::new(),
            memory: None,
            recent_log: Vec::new(),
            build_info: None,
            preface: None,
            flight_ring: Vec::new(),
            wait_profiles: Vec::new(),
            incidents: Vec::new(),
            native_actors: Vec::new(),
            shadow_stacks: Vec::new(),
            truncations: Vec::new(),
            isolate_forensics: None,
        }
    }

    /// Fill `recent_log` from the current VM or standalone-test backend.
    ///
    /// Production capture sites should use [`Self::capture_recent_log_from`]
    /// with their explicit scheduler backend.
    pub fn capture_recent_log(&mut self) {
        self.recent_log = crate::backend::recent_events()
            .into_iter()
            .map(LogEntry::from)
            .collect();
    }

    /// Fill `recent_log` from an explicitly selected VM backend.
    pub fn capture_recent_log_from(&mut self, backend: &crate::Backend) {
        self.recent_log = backend
            .recent_events()
            .into_iter()
            .map(LogEntry::from)
            .collect();
    }
}

/// Node / distribution snapshot.
///
/// OTP "Distribution Information": `=node:<node_name>`, the per-peer
/// `=visible_node` / `=hidden_node` / `=not_connected` entries with `Name`,
/// `Controller`, and `Creation`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeInfo {
    /// This node's name (OTP `=node:<node_name>`).
    pub name: String,
    /// The node creation word (OTP `Creation`, an instance discriminator).
    pub creation: Option<u32>,
    /// Connected/known peer nodes (OTP visible/hidden/not_connected entries).
    #[serde(default)]
    pub peers: Vec<PeerInfo>,
}

/// A single distribution peer entry.
///
/// OTP "Distribution Information" per-node fields: `Name`, `Creation`, and
/// connection visibility.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PeerInfo {
    /// The remote node name (OTP `Name`).
    pub name: String,
    /// Connection visibility: `visible`, `hidden`, or `not_connected`
    /// (OTP `=visible_node` / `=hidden_node` / `=not_connected`).
    pub visibility: String,
    /// The peer's creation word (OTP `Creation`).
    pub creation: Option<u32>,
}

/// Per-scheduler snapshot.
///
/// OTP "Scheduler Information" (`=scheduler:id`): the scheduler id, what it was
/// running, and its run-queue stats.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SchedulerInfo {
    /// Scheduler identifier (OTP `=scheduler:id`).
    pub id: u32,
    /// The pid of the process currently running on this scheduler, if any
    /// (OTP "Current Process").
    pub current_process: Option<String>,
    /// Number of processes in this scheduler's run queue (OTP "Run Queue").
    pub run_queue_len: Option<u64>,
}

/// Per-process snapshot.
///
/// OTP "Process Information" (`=proc:<pid>`): the fields an operator reads
/// first: pid, registered name, state, the entry point, current function,
/// reductions, stack+heap size, message-queue length.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProcessInfo {
    /// The process identifier (OTP `=proc:<pid>` heading).
    pub pid: String,
    /// The registered name, if any (OTP "Registered name").
    pub registered_name: Option<String>,
    /// The process state, e.g. `Running` / `Waiting` / `Scheduled` / `Exiting`
    /// (OTP "State").
    pub state: String,
    /// The `spawn`/`spawn_link` entry point, `module:function/arity`
    /// (OTP "Spawned as").
    pub spawned_as: Option<String>,
    /// The current function, `module:function/arity` (OTP "Current call").
    pub current_function: Option<String>,
    /// Reductions consumed (OTP "Reductions").
    pub reductions: Option<u64>,
    /// Stack + heap size in words (OTP "Stack+heap").
    pub stack_heap_words: Option<u64>,
    /// Message-queue length (OTP "Message queue length").
    pub message_queue_len: Option<u64>,
}

/// Loaded-module summary.
///
/// OTP "Loaded Module Information" (`=mod:<module_name>`): the module name and
/// current code size in bytes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModuleInfo {
    /// The module name (OTP `=mod:<module_name>`).
    pub name: String,
    /// Current code size in bytes, if known (OTP "Current size").
    pub current_size_bytes: Option<u64>,
    /// Old (not-yet-purged) code size in bytes, if any (OTP "Old size").
    pub old_size_bytes: Option<u64>,
}

/// A single native crate compiled into the binary.
///
/// Serializable form of `dreamvm_resources::NativeCrate` stored in a dump.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NativeCrateEntry {
    /// The crate name (e.g. `ex_tokenize_native`).
    pub name: String,
    /// The dependency source spec (a version or path).
    pub source: String,
    /// Whether the assembly manifest selected DREAM's Rustler source shim for
    /// this crate.
    ///
    /// The default keeps schema-v1 dumps written before this additive field
    /// readable; those dumps had no way to distinguish the choice and
    /// therefore decode it as `false`.
    #[serde(default)]
    pub rustler_shim: bool,
}

/// One application archive carried by an assembled binary.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApplicationBuildEntry {
    /// OTP application name.
    pub name: String,
    /// Version verified against the `.app` resource.
    pub version: String,
    /// SHA-256 of the canonical archive.
    pub sha256: String,
}

/// The native build manifest: "which native crate versions was this node
/// running", answered at the crash site instead of being a forensic question.
///
/// A DREAM-native crashdump section (no OTP `=` analogue): the same manifest
/// `dreamvm:build_info/0` reports, folded into the dump so a fault report is
/// self-describing about its native surface. `generated` is `false` for a plain
/// downloadable `dreamvm` (nothing third-party compiled in); `true` for a
/// `dreamvm build` output, which then carries the Rust target,
/// manifest/lockfile hashes, and crate list. Flows into the CBOR dump and the
/// `dreamvm crashdump` JSON view; it is not part of the fixed OTP
/// `crashdump_viewer` text schema.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BuildInfoSection {
    /// Whether this binary was produced by `dreamvm build` (E1 assembly).
    pub generated: bool,
    /// The selected generated runtime profile.
    #[serde(default)]
    pub runtime_profile: Option<String>,
    /// SHA-256 of the exact compressed OTP runtime archive.
    #[serde(default)]
    pub otp_archive_sha256: Option<String>,
    /// SHA-256 of the exact compressed Elixir runtime archive.
    #[serde(default)]
    pub elixir_archive_sha256: Option<String>,
    /// The Rust target triple selected for the generated executable.
    #[serde(default)]
    pub rust_target: Option<String>,
    /// The SHA-256 of the generated Cargo manifest, if generated.
    pub manifest_sha256: Option<String>,
    /// The SHA-256 of the generated lockfile, if generated.
    pub lockfile_sha256: Option<String>,
    /// Ordered application payloads matching code-path order.
    #[serde(default)]
    pub applications: Vec<ApplicationBuildEntry>,
    /// SHA-256 over the ordered application identities and archive digests.
    #[serde(default)]
    pub application_bundle_sha256: Option<String>,
    /// The compiled-in native crates in manifest order (empty when not
    /// generated).
    #[serde(default)]
    pub natives: Vec<NativeCrateEntry>,
}

/// ETS table summary.
///
/// OTP "ETS Tables" (`=ets:<owner>`): the owner pid, table name/id, type,
/// object count, and memory words.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EtsTableInfo {
    /// The owning process (OTP `=ets:<owner>`).
    pub owner: String,
    /// The table name (OTP "Name").
    pub name: String,
    /// The table type: `set` / `bag` / `duplicate_bag` / `ordered_set`
    /// (OTP "Type").
    pub table_type: String,
    /// Number of objects in the table (OTP "Objects").
    pub object_count: Option<u64>,
    /// Words allocated to table data (OTP "Words").
    pub words: Option<u64>,
}

/// Per-port snapshot.
///
/// OTP "Port Information" (the `=port:<Id>` block): the port id, its state
/// flags, the connected (owner) pid, the driver/program name the port
/// controls, the table slot, and the I/O byte counters. DREAM's ports are
/// host-driven (spawn / fd / in-VM linked-in drivers); the fields DREAM does
/// not track for a port (links, monitors, suspended lists, task flags, an
/// OTP-style registered name, and the opaque port-data term) are left absent
/// rather than fabricated (they map to empty/`None` in the erly `PortEntry`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PortInfo {
    /// The port identifier, as its `erly_symbols::Port` display form
    /// `#Port<node.id>` (OTP `=port:<Id>` heading).
    pub id: String,
    /// The port's table slot (OTP "Slot"). DREAM has no port-table array index
    /// distinct from the port's numeric id, so this carries the numeric port
    /// id, DREAM's analogue of OTP's `internal_port_index`.
    pub slot: Option<u64>,
    /// The connected (owning) process, as a pid display string (OTP
    /// "Connected"). Every live DREAM port has an owner, so the erly
    /// `CONNECTED` state flag is set whenever this is present.
    pub connected_pid: Option<String>,
    /// The driver / program name the port controls (OTP
    /// `Port controls <desc>: <name>`): the command for a spawn port, the
    /// linked-in driver name for an in-VM driver port.
    pub name: Option<String>,
    /// Whether the port delivers binary payloads (erly `BINARY_IO` state flag).
    pub binary_mode: bool,
    /// Bytes the port has delivered up to Erlang (OTP "Input", `prt->bytes_in`).
    pub input_bytes: Option<u64>,
    /// Bytes Erlang has written to the port (OTP "Output", `prt->bytes_out`).
    pub output_bytes: Option<u64>,
    /// Bytes queued but not yet flushed (OTP "Queue", `erts_ioq_size`).
    pub queue_bytes: Option<u64>,
}

/// VM memory totals for the `=memory` section.
///
/// OTP `=memory` (the same key set as `erlang:memory/0`): `total`,
/// `processes`, `processes_used`, `system`, `atom`, `atom_used`, `binary`,
/// `code`, `ets`, all in bytes.
///
/// DREAM has no `alloc_util` carrier accounting, so it cannot report the full
/// OTP breakdown. Only the totals DREAM can compose from real state are
/// populated; every other key stays `None` and the encoder omits its line
/// (absent, not a fabricated zero). Today the capture site fills:
/// `processes` (sum of per-process stack+heap words x 8) and `code` (sum of
/// loaded-module current code sizes). `total` is deliberately left `None`
/// rather than emit a partial sum that omits the untracked carriers.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct MemoryStats {
    /// Total memory in bytes (OTP `total`).
    pub total: Option<u64>,
    /// Memory attributed to processes in bytes (OTP `processes`).
    pub processes: Option<u64>,
    /// Memory actually used by processes in bytes (OTP `processes_used`).
    pub processes_used: Option<u64>,
    /// System memory in bytes (OTP `system`).
    pub system: Option<u64>,
    /// Memory attributed to atoms in bytes (OTP `atom`).
    pub atom: Option<u64>,
    /// Memory actually used by atoms in bytes (OTP `atom_used`).
    pub atom_used: Option<u64>,
    /// Memory attributed to the binary heap in bytes (OTP `binary`).
    pub binary: Option<u64>,
    /// Memory attributed to loaded code in bytes (OTP `code`).
    pub code: Option<u64>,
    /// Memory attributed to ETS tables in bytes (OTP `ets`).
    pub ets: Option<u64>,
}

/// A single captured log line from the ring buffer.
///
/// Flattens a [`LogEvent`] into a serde-friendly shape: the OTP level name,
/// the rendered message, and the flattened metadata pairs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogEntry {
    /// The OTP severity level name (`emergency`..`debug`).
    pub level: String,
    /// The rendered message text.
    pub message: String,
    /// Flattened metadata key/value pairs.
    #[serde(default)]
    pub meta: Vec<(String, String)>,
}

impl From<LogEvent> for LogEntry {
    fn from(e: LogEvent) -> Self {
        LogEntry {
            level: e.level.atom_name().to_string(),
            message: e.message,
            meta: e.meta,
        }
    }
}

impl LogEntry {
    /// Reconstruct a [`LogEvent`] from this entry. Returns `None` if the level
    /// name is not one of the eight OTP levels (a corrupt or future dump).
    pub fn to_log_event(&self) -> Option<LogEvent> {
        let level = Level::from_atom_name(&self.level)?;
        Some(LogEvent::new(
            level,
            self.message.clone(),
            self.meta.clone(),
        ))
    }
}

/// Serialise a [`CrashDump`] to CBOR (RFC 8949) on `w`.
///
/// The complement of [`read_crashdump`]. Uses `ciborium` (the workspace CBOR
/// dep).
///
/// # Errors
///
/// Any I/O or serialisation failure is returned as a `String` so the
/// fatal-fault writer can log it without a heavyweight error type on the path.
pub fn write_crashdump<W: Write>(dump: &CrashDump, w: W) -> Result<(), String> {
    ciborium::into_writer(dump, w).map_err(|e| format!("crashdump CBOR encode failed: {e}"))
}

/// Emit a [`CrashDump`] in the OTP text format understood by
/// `crashdump_viewer:start/1` and `:recon` dump tools.
///
/// `erly_crashdump_encode::encode` is the OTP `erl_crash.dump` text-format
/// encoder. This function maps DREAM's owned [`CrashDump`] model into the
/// encoder's input via the producer builder
/// ([`erly_crashdump::CrashDump::builder`]) and hands it to `encode`, so the
/// format lives in exactly one place. The encoder owns section ordering, the
/// mandatory `=memory` / `=loaded_modules` / `=atoms` frames, and the `=end`
/// terminator.
///
/// # Section mapping (DREAM model -> erly builder)
///
/// - General info -> [`CrashDumpHeader`] (`dump_version` pinned to `0.5` and
///   `triggering_thread` copied from the capture context; DREAM has no taint
///   tracking, so `taints` is `None`).
/// - [`CrashDump::processes`] -> [`ProcessEntry`] (`.processes`).
/// - [`CrashDump::modules`] -> [`LoadedModulesSummary`] (`.loaded_modules`).
/// - [`CrashDump::ets_tables`] -> [`EtsTableEntry`] (`.ets_tables`).
/// - [`CrashDump::ports`] -> [`PortEntry`] (`.ports`, the `=port:<Id>` blocks).
/// - [`CrashDump::memory`] -> [`MemoryInfo`] (`.memory`, the `=memory` totals
///   DREAM can report; untracked keys are omitted, not zeroed).
/// - [`CrashDump::schedulers`] -> [`ErlySchedulerInfo`] (`.schedulers`).
/// - [`CrashDump::node`] -> [`DistributionSummary`] (`.distribution`) and the
///   builder's `.local_node(...)`; absent node maps to `=no_distribution`.
/// - [`CrashDump::atom_count`] -> `header.atom_count` and
///   [`CrashDump::atoms`] -> the `=atoms` body. OTP writes the table from the
///   last admission backward (`dump_atoms` walks `erts_atom_table` backward),
///   and `crashdump_viewer:get_atoms1/4` numbers the lines from `Atoms:` down
///   to 1, so the captured VM-local admission order is reversed on the way
///   out.
/// - `.truncated(false)`: DREAM's producer builds the whole dump before
///   writing, so it always emits a complete (`=end`-terminated) dump.
///
/// Identity fields DREAM stores as strings (pids, registered names, node
/// names) are parsed back into the typed `erly_symbols` forms; an entry whose
/// identity does not parse is dropped rather than fabricated. [`CrashDump`]'s
/// `recent_log` has no OTP `erl_crash.dump` section (its analogue is the SASL
/// log on disk) and is not emitted here; it is carried in the CBOR dump and
/// rendered by `dreamvm crashdump`.
///
/// # Errors
///
/// Any I/O failure is returned as a `String`, keeping the fatal-fault path
/// allocation-light and panic-free.
pub fn emit_text<W: Write>(dump: &CrashDump, w: &mut W) -> Result<(), String> {
    let text = render_otp_text(dump);
    w.write_all(text.as_bytes())
        .map_err(|e| format!("crashdump text write failed: {e}"))
}

/// Convenience: render the OTP text crashdump to an owned `String`.
///
/// Useful for tests and for callers that need the text in memory before
/// writing to disk (e.g. to check the budget before flushing).
pub fn crashdump_to_text(dump: &CrashDump) -> String {
    render_otp_text(dump)
}

/// Render the memory and allocator portion of a runtime diagnostic.
///
/// Unknown memory values are omitted, as in the crashdump schema. DREAM uses
/// the Rust global allocator and does not expose ERTS allocated-area counters;
/// their numeric fields remain absent instead of reporting zero bytes.
#[doc(hidden)]
pub fn system_info_memory_text(memory: &MemoryStats, runtime_counts: &[(&str, u64)]) -> String {
    use std::fmt::Write;
    let mut output = String::from("=memory\n");
    for (name, value) in [
        ("total", memory.total),
        ("processes", memory.processes),
        ("processes_used", memory.processes_used),
        ("system", memory.system),
        ("atom", memory.atom),
        ("atom_used", memory.atom_used),
        ("binary", memory.binary),
        ("code", memory.code),
        ("ets", memory.ets),
    ] {
        if let Some(value) = value {
            let _ = writeln!(output, "{name}: {value}");
        }
    }
    output.push_str(
        "=allocated_areas\n\
         =allocator:sys_alloc\noption e: true\noption m: rust_global\n",
    );
    output.push_str("=dream_runtime\n");
    for (name, value) in runtime_counts {
        let _ = writeln!(output, "{name}: {value}");
    }
    output
}

/// Map DREAM's owned [`CrashDump`] into the erly producer builder and encode
/// it to the OTP text format.
///
/// Table types and port driver names borrow the input dump through the
/// synchronous encode call.
fn render_otp_text(dump: &CrashDump) -> String {
    let header = CrashDumpHeader {
        // OTP's current crash-dump format version; `crashdump_viewer`
        // accepts up to 0.5 (erl_crash_dump.c:566).
        dump_version: "0.5".to_string(),
        created: dump.created.clone(),
        slogan: dump.slogan.clone(),
        system_version: dump.system_version.clone(),
        // The header carries a u32 count; DREAM's optional u64 saturates.
        atom_count: dump
            .atom_count
            .map(|n| u32::try_from(n).unwrap_or(u32::MAX))
            .unwrap_or(0),
        // OTP writes the scheduler number when capture begins on a scheduler
        // and the host thread name otherwise. Preserve the observed value;
        // `unknown` is honest for older or context-free CBOR dumps.
        triggering_thread: dump
            .triggering_thread
            .clone()
            .unwrap_or_else(|| "unknown".to_string()),
        // DREAM has no NIF/driver taint tracking; the line is absent.
        taints: None,
    };

    let processes: Vec<ProcessEntry<'static>> =
        dump.processes.iter().filter_map(map_process).collect();

    let modules: Vec<LoadedModuleEntry> = dump
        .modules
        .iter()
        .filter_map(|m| {
            Some(LoadedModuleEntry {
                module: Atom::from_str(&m.name).ok()?,
                current_code_size: m.current_size_bytes.unwrap_or(0),
                old_code_size: m.old_size_bytes,
            })
        })
        .collect();
    let loaded_modules = LoadedModulesSummary {
        // OTP's `Current code:` total; DREAM has no separate aggregate, so
        // sum the per-module current sizes.
        total_bytes: modules.iter().map(|m| m.current_code_size).sum(),
        old_total_bytes: None,
        modules,
    };

    let ets_tables: Vec<EtsTableEntry<'_>> = dump
        .ets_tables
        .iter()
        .map(|t| EtsTableEntry {
            owner: Pid::from_str(&t.owner).ok(),
            registered_name: Atom::from_str(&t.name).ok(),
            table_type: t.table_type.as_str(),
            size: t.object_count.unwrap_or(0),
            // DREAM stores word count; the reader stores `Words * 8` and the
            // encoder divides back, so feed words*8 to round-trip the count.
            memory_bytes: t.words.unwrap_or(0).saturating_mul(8),
            // DREAM does not capture protection; the encoder omits an empty
            // `Protection:` line.
            protection: "",
            table_id: None,
            buckets: None,
            chain_length_avg: None,
            chain_length_max: None,
            chain_length_min: None,
            chain_length_std_dev: None,
            chain_length_expected_std_dev: None,
            fixed: None,
            compressed: None,
            write_concurrency: None,
            read_concurrency: None,
        })
        .collect();

    let schedulers: Vec<ErlySchedulerInfo> = dump
        .schedulers
        .iter()
        .map(|s| ErlySchedulerInfo {
            scheduler_id: s.id,
            sleep_info_flags: String::new(),
            sleep_info_aux_work: String::new(),
            current_port: None,
            run_queue_max_length: None,
            run_queue_high_length: None,
            run_queue_normal_length: s
                .run_queue_len
                .map(|n| u32::try_from(n).unwrap_or(u32::MAX)),
            run_queue_low_length: None,
            run_queue_port_length: None,
            run_queue_flags: String::new(),
            current_process: s
                .current_process
                .as_deref()
                .and_then(|p| Pid::from_str(p).ok()),
            current_process_state: None,
            current_process_program_counter: None,
        })
        .collect();

    let distribution = map_distribution(dump.node.as_ref());

    // Omit malformed port headings; valid entries borrow the original name.
    let ports: Vec<PortEntry<'_>> = dump
        .ports
        .iter()
        .filter_map(|p| {
            let port = Port::from_str(&p.id).ok()?;
            let connected_pid = p
                .connected_pid
                .as_deref()
                .and_then(|s| Pid::from_str(s).ok());
            // OTP sets CONNECTED whenever the port has an owner process; every
            // live DREAM port does. BINARY_IO mirrors the port's binary mode.
            let mut flags = std::collections::BTreeSet::new();
            if connected_pid.is_some() {
                flags.insert(PortFlag::Connected);
            }
            if p.binary_mode {
                flags.insert(PortFlag::BinaryIo);
            }
            Some(PortEntry {
                port,
                state: PortState { flags, raw: None },
                connected_pid,
                driver: p.name.as_deref().unwrap_or_default(),
                // DREAM does not track these per-port in the crash dump; absent,
                // not fabricated.
                links: Vec::new(),
                task_flags: None,
                slot: p.slot,
                monitors: Vec::new(),
                suspended: Vec::new(),
                registered_name: None,
                input_bytes: p.input_bytes,
                output_bytes: p.output_bytes,
                queue_bytes: p.queue_bytes,
                port_data: None,
            })
        })
        .collect();

    // Memory totals. Only the keys DREAM tracks are `Some`; the encoder omits
    // a `None` key's line (honest absence, not a fabricated zero).
    let memory = dump
        .memory
        .as_ref()
        .map(|m| MemoryInfo {
            total: m.total,
            processes: m.processes,
            processes_used: m.processes_used,
            system: m.system,
            atom: m.atom,
            atom_used: m.atom_used,
            binary: m.binary,
            code: m.code,
            ets: m.ets,
            other: Vec::new(),
        })
        .unwrap_or_default();

    // The local-node atom is informational for the built value (the encoder
    // prints the local node as id 0 regardless). Carry the real node name when
    // the node was distributed, else the `nonode@nohost` default.
    let local_node = dump
        .node
        .as_ref()
        .and_then(|n| Atom::from_str(&n.name).ok())
        .unwrap_or_else(|| Atom::from_str("nonode@nohost").expect("nonode@nohost is a valid atom"));

    // OTP's `dump_atoms` walks the atom table from the last index down, and
    // `crashdump_viewer` numbers the lines it reads from `Atoms:` down to 1.
    // The capture stores admission order, so reverse it here. A name that is
    // not a valid atom cannot have come from the atom table, so it is dropped
    // rather than fabricated.
    let atoms: Vec<Atom> = dump
        .atoms
        .iter()
        .rev()
        .filter_map(|name| Atom::from_str(name).ok())
        .collect();

    let built = erly_crashdump::CrashDump::builder(header)
        .atoms(atoms)
        .processes(processes)
        .loaded_modules(loaded_modules)
        .ets_tables(ets_tables)
        .ports(ports)
        .memory(memory)
        .schedulers(schedulers)
        .distribution(distribution)
        .local_node(local_node)
        // DREAM's producer builds the whole dump in memory before writing, so
        // it never emits a truncated dump; `false` keeps the `=end` marker.
        .truncated(false)
        .build();

    erly_crashdump_encode::encode(&built)
}

/// Map one DREAM [`ProcessInfo`] to an erly [`ProcessEntry`]. Returns `None`
/// when the pid string does not parse (a malformed identity is dropped rather
/// than fabricated). Unknown counters stay absent so their text lines are omitted.
fn map_process(p: &ProcessInfo) -> Option<ProcessEntry<'static>> {
    Some(ProcessEntry {
        pid: Pid::from_str(&p.pid).ok()?,
        registered_name: p
            .registered_name
            .as_deref()
            .and_then(|n| Atom::from_str(n).ok()),
        state: map_process_state(&p.state),
        spawned_as: p.spawned_as.as_deref().and_then(parse_mfa),
        last_scheduled_in_for: None,
        current_call: p.current_function.as_deref().and_then(parse_mfa),
        message_queue_length: p
            .message_queue_len
            .map(|n| u32::try_from(n).unwrap_or(u32::MAX)),
        heap_fragment_count: None,
        heap_fragment_data: None,
        last_calls: Vec::new(),
        heap_total_words: p.stack_heap_words,
        // DREAM does not distinguish heap generations; no old-heap line.
        old_heap_words: None,
        links: Vec::new(),
        monitors: Vec::new(),
        reductions: p.reductions,
        memory_bytes: None,
        program_counter: None,
        spawned_by: None,
        internal_state: None,
        heap_unused: None,
        old_heap_unused: None,
        bin_vheap: None,
        old_bin_vheap: None,
        bin_vheap_unused: None,
        old_bin_vheap_unused: None,
    })
}

/// Map DREAM's `State:` string to the erly [`ProcessState`] enum. The names
/// match OTP's `dump_process_state` dumper output; an unrecognised string is
/// carried verbatim as [`ProcessState::Other`].
fn map_process_state(state: &str) -> ProcessState {
    match state {
        "Running" => ProcessState::Running,
        "Scheduled" => ProcessState::Scheduled,
        "Waiting" => ProcessState::Waiting,
        "Suspended" => ProcessState::Suspended,
        "Garbing" => ProcessState::Garbing,
        "Exiting" => ProcessState::Exiting,
        "Non Existing" => ProcessState::NonExisting,
        "Undefined" => ProcessState::Undefined,
        other => ProcessState::Other(other.to_string()),
    }
}

/// Parse a `module:function/arity` string (DREAM's `spawned_as` /
/// `current_function` shape) into [`MfaArgs`]. Returns `None` when the string
/// is not in that canonical form, so a non-conforming value is dropped rather
/// than emitted as a malformed `Spawned as:` line.
fn parse_mfa(s: &str) -> Option<MfaArgs<'static>> {
    let (mf, arity_str) = s.rsplit_once('/')?;
    let arity: u8 = arity_str.trim().parse().ok()?;
    let (module, function) = mf.split_once(':')?;
    Some(MfaArgs {
        module: Atom::from_str(module).ok()?,
        function: Atom::from_str(function).ok()?,
        args: MfaArgsKind::Arity(arity),
    })
}

/// Map DREAM's optional [`NodeInfo`] to an erly [`DistributionSummary`].
/// Absent node -> `no_distribution`. Peers are bucketed by their visibility
/// string; unparseable node names are dropped.
fn map_distribution(node: Option<&NodeInfo>) -> DistributionSummary {
    let Some(node) = node else {
        return DistributionSummary {
            no_distribution: true,
            ..DistributionSummary::default()
        };
    };
    let mut dist = DistributionSummary {
        local_node: NodeName::parse(&node.name).ok(),
        ..DistributionSummary::default()
    };
    for peer in &node.peers {
        let Ok(name) = NodeName::parse(&peer.name) else {
            continue;
        };
        match peer.visibility.as_str() {
            "visible" => dist.visible_nodes.push(name),
            "hidden" => dist.hidden_nodes.push(name),
            _ => dist.not_connected_nodes.push(name),
        }
    }
    dist
}

/// Read a [`CrashDump`] back from CBOR on `r`, validating the magic tag and
/// schema version.
///
/// # Errors
///
/// Rejects a file that is not a DREAM crashdump ([`CrashDumpError::BadMagic`])
/// or one written by a newer, incompatible schema
/// ([`CrashDumpError::UnsupportedVersion`]).
pub fn read_crashdump<R: Read>(r: R) -> Result<CrashDump, CrashDumpError> {
    let dump: CrashDump =
        ciborium::from_reader(r).map_err(|e| CrashDumpError::Decode(e.to_string()))?;
    if dump.magic != CRASHDUMP_MAGIC {
        return Err(CrashDumpError::BadMagic { found: dump.magic });
    }
    if dump.version > CRASHDUMP_VERSION {
        return Err(CrashDumpError::UnsupportedVersion {
            found: dump.version,
            supported: CRASHDUMP_VERSION,
        });
    }
    Ok(dump)
}

/// Render a [`CrashDump`] to pretty (indented) JSON for operator consumption.
///
/// This is what `dreamvm crashdump <file>` prints. Serialisation of a plain data
/// model to JSON cannot fail in practice; on the impossible error a diagnostic
/// JSON object is returned rather than panicking on the reader path.
pub fn crashdump_to_json(dump: &CrashDump) -> String {
    serde_json::to_string_pretty(dump)
        .unwrap_or_else(|e| format!("{{\"error\":\"crashdump JSON render failed: {e}\"}}"))
}

// ---------------------------------------------------------------------------
// Unified Live & Post-Mortem Snapshot Extensions (`dreamvm:snapshot/1`, `crashdump query`, `mcp`)
// ---------------------------------------------------------------------------

/// Tiered query granularity shared across `dreamvm:snapshot/1`, `dreamvm crashdump query`, and `dreamvm mcp`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotTier {
    /// Compact top-card summary (`<= 4 KiB` target).
    Summary,
    /// Selected named sections with bounded per-section budgets.
    Section,
    /// Unabridged dump across all requested sections.
    Full,
}

impl SnapshotTier {
    /// Parse `"summary" | "section" | "full"`.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "summary" => Some(Self::Summary),
            "section" => Some(Self::Section),
            "full" => Some(Self::Full),
            _ => None,
        }
    }

    /// Canonical lowercase atom/JSON label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Summary => "summary",
            Self::Section => "section",
            Self::Full => "full",
        }
    }
}

/// Epistemic collection mode embedded at the top of every live snapshot or crashdump.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotPreface {
    /// `"live_two_pass" | "crash_frozen_atomic" | "sim_deterministic"`.
    pub collection_mode: String,
    /// `"summary" | "section" | "full"`.
    pub tier: String,
    /// Correlated `IncidentId` when triggered by a crash/incident.
    #[serde(default)]
    pub incident_id: Option<u64>,
    /// Per-scheduler `FlightRing` coverage bounds.
    #[serde(default)]
    pub flight_ring_coverage: Vec<FlightRingCoverage>,
    /// Number of items truncated by bounds enforcement.
    #[serde(default)]
    pub truncated_items: u64,
    /// Total bytes omitted across truncated items.
    #[serde(default)]
    pub omitted_bytes: u64,
}

/// Per-scheduler `FlightRing` coverage window metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlightRingCoverage {
    /// Scheduler index (`0`-based).
    pub sched_id: u16,
    /// Ring slot capacity (`65,536` default).
    pub capacity: u64,
    /// Total events written since boot.
    pub written_events: u64,
    /// Earliest timestamp (`ns`) observed on this ring.
    pub first_ts_ns: u64,
    /// Latest timestamp (`ns`) observed on this ring.
    pub last_ts_ns: u64,
}

/// Serializable `FlightEvent` entry in the unified CBOR/JSON schema.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlightEventEntry {
    /// Monotonic sequence number within the scheduler ring.
    pub seq: u64,
    /// Scheduler index.
    pub sched_id: u16,
    /// Event kind (`sched_in`, `sched_out`, `send`, `recv`, `spawn`, `exit`, `link`, `gc`, `dirty`, `boundary_cross`).
    pub kind: String,
    /// Deschedule reason (`none`, `preempt`, `recv_wait`, `trap_offload`, `yield`, `exited`).
    pub deschedule_reason: String,
    /// Actor PID display string.
    pub actor_pid: String,
    /// Peer PID or auxiliary scalar detail.
    pub peer_or_aux: u64,
    /// Reductions associated with the slice/event.
    pub reductions: u32,
    /// Execution home tag (`0` = BEAM, `1..=5` = Rust homes).
    pub home_tag: u8,
}

/// Serializable 4-bucket wait profile for one actor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitProfileEntry {
    /// Actor PID display string.
    pub pid: String,
    /// Nanoseconds spent executing turns.
    pub executing_ns: u64,
    /// Nanoseconds spent runnable waiting on scheduler run queues.
    pub run_queue_wait_ns: u64,
    /// Nanoseconds spent parked waiting on mailbox/timers.
    pub receive_wait_ns: u64,
    /// Nanoseconds spent parked on trap/async/dirty offloads.
    pub trap_offload_wait_ns: u64,
}

/// Serializable crash-frozen incident summary (`IncidentId(u64)`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IncidentEntry {
    /// Monotonic `IncidentId`.
    pub incident_id: u64,
    /// Timestamp (`ns`) when frozen.
    pub timestamp_ns: u64,
    /// Crashed process PID string.
    pub crashed_pid: String,
    /// Owning scheduler index.
    pub sched_id: u16,
    /// Exit reason summary.
    pub exit_reason: String,
    /// Unique recent sender PIDs extracted from `FlightRing`.
    #[serde(default)]
    pub recent_senders: Vec<String>,
    /// Frozen causal/scheduler events involving `crashed_pid`.
    #[serde(default)]
    pub events: Vec<FlightEventEntry>,
    /// Wait profile of `crashed_pid` at exit.
    pub wait_profile: Option<WaitProfileEntry>,
    /// Captured Rust panic backtrace when exited via `{rust_panic, _}`.
    #[serde(default)]
    pub native_backtrace: Option<String>,
    /// Rendered `#[derive(Inspect)]` state when available.
    #[serde(default)]
    pub inspected_state: Option<String>,
    /// Normalized crash spine fingerprint (`0` when uncomputed).
    #[serde(default)]
    pub fingerprint: u64,
    /// Occurrence count of `fingerprint` within the retained incident window.
    #[serde(default)]
    pub occurrence: u32,
    /// Continuous stitched polyglot stack frames (`BEAM + ShadowRing + Boundary + Rust`).
    #[serde(default)]
    pub stitched_stack: Vec<String>,
    /// Elided tail-call frames captured by `ShadowRing` when armed.
    #[serde(default)]
    pub shadow_frames: Vec<String>,
    /// Count of middle `ShadowRing` frames rolled off between `head` and `tail`.
    #[serde(default)]
    pub shadow_dropped: u64,
    /// Attributed agent/operator triage annotations (`{agent, SessionId, ClientId}`).
    #[serde(default)]
    pub annotations: Vec<IncidentAnnotationEntry>,
}

/// Attributed triage annotation attached to an [`IncidentEntry`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IncidentAnnotationEntry {
    /// Principal identity (`{agent, SessionId, ClientId}` or operator handle).
    pub principal: String,
    /// Concise root-cause summary.
    pub summary: String,
    /// Proposed remediation or follow-up steps.
    #[serde(default)]
    pub proposed_next_steps: Vec<String>,
    /// Monotonic or wall-clock annotation timestamp (`ns`).
    #[serde(default)]
    pub timestamp_ns: u64,
}

/// Serializable native Rust actor entry (`=proc_native_state` / `dreamvm_native:info`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeActorEntry {
    /// Process PID string.
    pub pid: String,
    /// Registered type atom or home kind (`async`, `gen_server`, `fiber`, `thread`).
    pub type_name: String,
    /// Execution home (`async`, `thread`, `fiber`, `service`, `with_process`).
    pub home: String,
    /// VM `RegionOwner` heap bytes.
    pub vm_heap_bytes: u64,
    /// Exact `OriginAlloc` attributed Rust heap bytes.
    pub rust_heap_bytes: u64,
    /// Current suspend point (`none`, `await_mailbox`, `beam_reentry`).
    pub suspend_point: String,
    /// Held owner-tracked resources `(label, count)`.
    #[serde(default)]
    pub held_resources: Vec<(String, u64)>,
    /// Rendered `#[derive(Inspect)]` diagnostic state (`$redacted` / `$opaque` / map summary).
    #[serde(default)]
    pub inspected_state: Option<String>,
    /// Post-unwind Rust backtrace if exited via `{rust_panic, _}`.
    #[serde(default)]
    pub panic_backtrace: Option<String>,
}

/// Serializable `ShadowRing` tail-call history entry (`DBG-2`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShadowStackEntry {
    /// Process PID string.
    pub pid: String,
    /// Collapsed head + rolling tail frames (`M:F/A` + repeat count).
    #[serde(default)]
    pub frames: Vec<String>,
    /// Number of middle frames elided between head and tail windows.
    pub elided_gap: u64,
}

/// Explicit `{dreamvm_truncated, Reason, OmittedBytes}` marker produced by bounded capture.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TruncationMarker {
    /// Section or field where truncation occurred (e.g. `"max_procs"`, `"max_bytes"`).
    pub reason: String,
    /// Exact byte or item count omitted.
    pub omitted_bytes: u64,
}

impl TruncationMarker {
    /// Formats the canonical BEAM diagnostic marker string `{dreamvm_truncated, Reason, OmittedBytes}`.
    #[must_use]
    pub fn to_beam_marker_string(&self) -> String {
        format!(
            "{{dreamvm_truncated, {}, {}}}",
            self.reason, self.omitted_bytes
        )
    }
}

/// Truncate a UTF-8 diagnostic string to `max_bytes` on a character boundary, returning
/// an explicit [`TruncationMarker`] when bytes were omitted.
#[must_use]
pub fn truncate_diagnostic_str(
    input: &str,
    max_bytes: usize,
    reason: &str,
) -> (String, Option<TruncationMarker>) {
    if input.len() <= max_bytes {
        return (input.to_string(), None);
    }
    let mut cut = max_bytes;
    while cut > 0 && !input.is_char_boundary(cut) {
        cut -= 1;
    }
    let omitted = (input.len() - cut) as u64;
    let marker = TruncationMarker {
        reason: reason.to_string(),
        omitted_bytes: omitted,
    };
    let rendered = format!("{}...{}", &input[..cut], marker.to_beam_marker_string());
    (rendered, Some(marker))
}

/// Project a [`CrashDump`] into tiered JSON (`summary | section | full`) with optional
/// section filtering (`processes`, `schedulers`, `memory`, `ets`, `modules`, `ports`,
/// `flight_ring`, `wait_profiles`, `incidents`, `native_actors`, `shadow_stacks`, `recent_log`, `build_info`).
///
/// Shared across `dreamvm crashdump query` and `dreamvm mcp`.
pub fn query_crashdump_value(
    dump: &CrashDump,
    tier: SnapshotTier,
    sections: &[String],
    max_items: Option<usize>,
) -> serde_json::Value {
    let limit = max_items.unwrap_or(match tier {
        SnapshotTier::Summary => 10,
        SnapshotTier::Section => 100,
        SnapshotTier::Full => usize::MAX,
    });
    let wants = |name: &str| -> bool {
        sections.is_empty() || sections.iter().any(|s| s == name || s == "all")
    };

    if tier == SnapshotTier::Summary && sections.is_empty() {
        let mut top_reds: Vec<&ProcessInfo> = dump.processes.iter().collect();
        top_reds.sort_by_key(|p| std::cmp::Reverse(p.reductions.unwrap_or(0)));
        top_reds.truncate(limit.min(5));

        let mut top_q: Vec<&ProcessInfo> = dump.processes.iter().collect();
        top_q.sort_by_key(|p| std::cmp::Reverse(p.message_queue_len.unwrap_or(0)));
        top_q.truncate(limit.min(5));

        let incident_cards: Vec<serde_json::Value> = dump
            .incidents
            .iter()
            .take(limit.min(5))
            .map(|inc| {
                serde_json::json!({
                    "incident_id": inc.incident_id,
                    "crashed_pid": inc.crashed_pid,
                    "sched_id": inc.sched_id,
                    "exit_reason": inc.exit_reason,
                    "recent_senders": inc.recent_senders,
                    "event_count": inc.events.len(),
                })
            })
            .collect();

        return serde_json::json!({
            "magic": dump.magic,
            "version": dump.version,
            "tier": "summary",
            "slogan": dump.slogan,
            "created": dump.created,
            "system_version": dump.system_version,
            "triggering_thread": dump.triggering_thread,
            "preface": dump.preface,
            "counts": {
                "schedulers": dump.schedulers.len(),
                "processes": dump.processes.len(),
                "native_actors": dump.native_actors.len(),
                "modules": dump.modules.len(),
                "ets_tables": dump.ets_tables.len(),
                "ports": dump.ports.len(),
                "flight_ring_events": dump.flight_ring.len(),
                "wait_profiles": dump.wait_profiles.len(),
                "incidents": dump.incidents.len(),
                "recent_log": dump.recent_log.len(),
                "truncations": dump.truncations.len(),
            },
            "memory": dump.memory,
            "top_reductions_processes": top_reds,
            "top_mailbox_processes": top_q,
            "incidents": incident_cards,
            "truncations": dump.truncations,
        });
    }

    if tier == SnapshotTier::Full && sections.is_empty() {
        return serde_json::to_value(dump).unwrap_or(serde_json::Value::Null);
    }

    let mut map = serde_json::Map::new();
    map.insert("magic".into(), serde_json::json!(dump.magic));
    map.insert("version".into(), serde_json::json!(dump.version));
    map.insert("tier".into(), serde_json::json!(tier.as_str()));
    if wants("summary") || wants("header") {
        map.insert("slogan".into(), serde_json::json!(dump.slogan));
        map.insert("created".into(), serde_json::json!(dump.created));
        map.insert(
            "system_version".into(),
            serde_json::json!(dump.system_version),
        );
        map.insert("preface".into(), serde_json::json!(dump.preface));
    }
    let mut extra_truncations: Vec<TruncationMarker> = dump.truncations.clone();
    macro_rules! insert_bounded_vec {
        ($key:literal, $vec:expr) => {
            if wants($key) {
                let total = $vec.len();
                let take_n = total.min(limit);
                if total > take_n {
                    extra_truncations.push(TruncationMarker {
                        reason: concat!("section_", $key, "_max_items").to_string(),
                        omitted_bytes: (total - take_n) as u64,
                    });
                }
                let slice: Vec<_> = $vec.iter().take(take_n).collect();
                map.insert($key.into(), serde_json::json!(slice));
            }
        };
    }
    insert_bounded_vec!("schedulers", dump.schedulers);
    insert_bounded_vec!("processes", dump.processes);
    insert_bounded_vec!("modules", dump.modules);
    insert_bounded_vec!("ets_tables", dump.ets_tables);
    if wants("ets") && !map.contains_key("ets_tables") {
        let slice: Vec<_> = dump.ets_tables.iter().take(limit).collect();
        map.insert("ets_tables".into(), serde_json::json!(slice));
    }
    insert_bounded_vec!("ports", dump.ports);
    if wants("memory") {
        map.insert("memory".into(), serde_json::json!(dump.memory));
    }
    if wants("node") || wants("distribution") {
        map.insert("node".into(), serde_json::json!(dump.node));
    }
    if wants("build_info") {
        map.insert("build_info".into(), serde_json::json!(dump.build_info));
    }
    insert_bounded_vec!("recent_log", dump.recent_log);
    insert_bounded_vec!("flight_ring", dump.flight_ring);
    insert_bounded_vec!("wait_profiles", dump.wait_profiles);
    insert_bounded_vec!("incidents", dump.incidents);
    insert_bounded_vec!("native_actors", dump.native_actors);
    insert_bounded_vec!("shadow_stacks", dump.shadow_stacks);
    if !extra_truncations.is_empty() {
        map.insert("truncations".into(), serde_json::json!(extra_truncations));
    }
    serde_json::Value::Object(map)
}

/// Render [`query_crashdump_value`] as pretty JSON.
#[must_use]
pub fn query_crashdump_json(
    dump: &CrashDump,
    tier: SnapshotTier,
    sections: &[String],
    max_items: Option<usize>,
) -> String {
    let val = query_crashdump_value(dump, tier, sections, max_items);
    serde_json::to_string_pretty(&val)
        .unwrap_or_else(|e| format!("{{\"error\":\"crashdump query JSON failed: {e}\"}}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a representative dump exercising every section, including the
    /// optional fields in both populated and absent forms.
    fn representative_dump() -> CrashDump {
        let mut dump = CrashDump::new(
            "Received SIGUSR1",
            "2026-05-29T12:34:56Z",
            "DREAM 0.5.0 [erts-dream] [64-bit]",
        );
        dump.triggering_thread = Some("scheduler:1".to_string());
        dump.atom_count = Some(12_345);
        dump.node = Some(NodeInfo {
            name: "dream@host".to_string(),
            creation: Some(2),
            peers: vec![PeerInfo {
                name: "peer@host".to_string(),
                visibility: "visible".to_string(),
                creation: Some(3),
            }],
        });
        dump.schedulers = vec![SchedulerInfo {
            id: 1,
            current_process: Some("<0.42.0>".to_string()),
            run_queue_len: Some(0),
        }];
        dump.processes = vec![
            ProcessInfo {
                pid: "<0.42.0>".to_string(),
                registered_name: Some("acceptance_counter".to_string()),
                state: "Running".to_string(),
                spawned_as: Some("acceptance:init/1".to_string()),
                current_function: Some("acceptance:loop/1".to_string()),
                reductions: Some(987_654),
                stack_heap_words: Some(2_584),
                message_queue_len: Some(3),
            },
            // A process with all-optional fields absent: proves the schema
            // round-trips a sparse process without fabricating values.
            ProcessInfo {
                pid: "<0.43.0>".to_string(),
                registered_name: None,
                state: "Waiting".to_string(),
                spawned_as: None,
                current_function: None,
                reductions: None,
                stack_heap_words: None,
                message_queue_len: None,
            },
        ];
        dump.modules = vec![ModuleInfo {
            name: "acceptance".to_string(),
            current_size_bytes: Some(4_096),
            old_size_bytes: None,
        }];
        dump.ets_tables = vec![EtsTableInfo {
            owner: "<0.42.0>".to_string(),
            name: "presence".to_string(),
            table_type: "set".to_string(),
            object_count: Some(7),
            words: Some(512),
        }];
        dump.ports = vec![
            PortInfo {
                id: "#Port<dream@host.3>".to_string(),
                slot: Some(3),
                connected_pid: Some("<0.42.0>".to_string()),
                name: Some("/bin/cat".to_string()),
                binary_mode: true,
                input_bytes: Some(128),
                output_bytes: Some(64),
                queue_bytes: Some(0),
            },
            // A ram_file driver port: owner + driver name, no byte counters.
            PortInfo {
                id: "#Port<dream@host.4>".to_string(),
                slot: Some(4),
                connected_pid: Some("<0.42.0>".to_string()),
                name: Some("ram_file_drv".to_string()),
                binary_mode: false,
                input_bytes: None,
                output_bytes: None,
                queue_bytes: None,
            },
        ];
        dump.memory = Some(MemoryStats {
            processes: Some(2_584 * 8),
            code: Some(4_096),
            ..MemoryStats::default()
        });
        dump.recent_log = vec![
            LogEntry {
                level: "error".to_string(),
                message: "supervisor: child terminated".to_string(),
                meta: vec![("mfa".to_string(), "acceptance:loop/1".to_string())],
            },
            LogEntry {
                level: "info".to_string(),
                message: "application started".to_string(),
                meta: Vec::new(),
            },
        ];
        dump
    }

    #[test]
    fn crashdump_text_preserves_unknown_zero_and_clamped_process_counters() {
        let mut dump = representative_dump();
        dump.processes[0].message_queue_len = Some(u64::MAX);
        let text = crashdump_to_text(&dump);
        let sparse_section = text
            .split("=proc:<0.43.0>\n")
            .nth(1)
            .unwrap()
            .split('=')
            .next()
            .unwrap();
        for key in ["Reductions:", "Message queue length:", "Stack+heap:"] {
            assert!(
                !sparse_section.contains(key),
                "invented {key}: {sparse_section}"
            );
        }
        let parsed = erly_crashdump::from_bytes(text.as_bytes()).unwrap();
        let sparse = &parsed.processes.processes[1];
        assert_eq!(sparse.reductions, None);
        assert_eq!(sparse.message_queue_length, None);
        assert_eq!(sparse.heap_total_words, None);
        assert_eq!(
            parsed.processes.processes[0].message_queue_length,
            Some(u32::MAX)
        );

        dump.processes[0].message_queue_len = Some(0);
        dump.processes[0].reductions = Some(0);
        dump.processes[0].stack_heap_words = Some(0);
        let text = crashdump_to_text(&dump);
        let parsed = erly_crashdump::from_bytes(text.as_bytes()).unwrap();
        let zero = &parsed.processes.processes[0];
        assert_eq!(zero.message_queue_length, Some(0));
        assert_eq!(zero.reductions, Some(0));
        assert_eq!(zero.heap_total_words, Some(0));
    }

    #[test]
    fn scheduler_without_run_queue_len_omits_queue_lines() {
        // A scheduler whose tracked normal length is unknown renders no
        // Run Queue * Length: lines at all; a present length renders
        // only the normal line, never the other four as invented 0s.
        let mut dump = representative_dump();
        dump.schedulers[0].run_queue_len = None;
        let text = crashdump_to_text(&dump);
        for key in [
            "Run Queue Normal Length:",
            "Run Queue Max Length:",
            "Run Queue High Length:",
            "Run Queue Low Length:",
            "Run Queue Port Length:",
        ] {
            assert!(!text.contains(key), "invented {key}: {text}");
        }

        dump.schedulers[0].run_queue_len = Some(0);
        let text = crashdump_to_text(&dump);
        assert!(text.contains("Run Queue Normal Length: 0"), "{text}");
        assert!(!text.contains("Run Queue Max Length:"), "{text}");
        assert!(!text.contains("Run Queue High Length:"), "{text}");
        assert!(!text.contains("Run Queue Low Length:"), "{text}");
        assert!(!text.contains("Run Queue Port Length:"), "{text}");
    }

    #[test]
    fn round_trips_through_cbor() {
        // The spine: build -> write CBOR -> read back -> structural equality.
        let dump = representative_dump();
        let mut buf = Vec::new();
        write_crashdump(&dump, &mut buf).expect("write");
        assert!(!buf.is_empty(), "CBOR output should be non-empty");

        let back = read_crashdump(buf.as_slice()).expect("read");
        assert_eq!(back, dump, "round-tripped dump must equal the original");
    }

    #[test]
    fn build_info_section_round_trips_and_renders() {
        // The E3 native manifest: a generated binary's build_info survives the
        // CBOR round trip and its crate names surface in the `dreamvm crashdump`
        // JSON view -- "which native crate versions was this node running".
        let mut dump = representative_dump();
        dump.build_info = Some(BuildInfoSection {
            generated: true,
            runtime_profile: Some("elixir".to_string()),
            otp_archive_sha256: Some("otpfeed".to_string()),
            elixir_archive_sha256: Some("elixirfeed".to_string()),
            rust_target: Some("x86_64-unknown-linux-gnu".to_string()),
            manifest_sha256: Some("deadbeef".to_string()),
            lockfile_sha256: Some("cafef00d".to_string()),
            applications: vec![ApplicationBuildEntry {
                name: "probe".to_string(),
                version: "1.0.0".to_string(),
                sha256: "appfeed".to_string(),
            }],
            application_bundle_sha256: Some("bundlefeed".to_string()),
            natives: vec![NativeCrateEntry {
                name: "ex_tokenize_native".to_string(),
                source: "1.3.0".to_string(),
                rustler_shim: true,
            }],
        });

        let mut buf = Vec::new();
        write_crashdump(&dump, &mut buf).expect("write");
        let back = read_crashdump(buf.as_slice()).expect("read");
        assert_eq!(
            back.build_info, dump.build_info,
            "the native build manifest must survive the CBOR round trip"
        );

        let json = crashdump_to_json(&dump);
        assert!(json.contains("ex_tokenize_native"), "{json}");
        assert!(json.contains("deadbeef"), "{json}");
        assert!(json.contains("appfeed"), "{json}");
        assert!(json.contains("bundlefeed"), "{json}");
        assert!(json.contains("otpfeed"), "{json}");
        assert!(json.contains("elixirfeed"), "{json}");
        assert!(json.contains("\"rustler_shim\": true"), "{json}");
    }

    #[test]
    fn older_schema_v1_native_entry_defaults_the_missing_shim_flag() {
        #[derive(Serialize)]
        struct OlderNativeCrateEntry<'a> {
            name: &'a str,
            source: &'a str,
        }

        let mut bytes = Vec::new();
        ciborium::into_writer(
            &OlderNativeCrateEntry {
                name: "older-native",
                source: "1.0.0",
            },
            &mut bytes,
        )
        .unwrap();
        let decoded: NativeCrateEntry = ciborium::from_reader(bytes.as_slice()).unwrap();
        assert_eq!(decoded.name, "older-native");
        assert_eq!(decoded.source, "1.0.0");
        assert!(!decoded.rustler_shim);
    }

    #[test]
    fn json_render_exposes_key_fields() {
        let dump = representative_dump();
        let json = crashdump_to_json(&dump);
        // General info.
        assert!(json.contains("\"magic\""), "{json}");
        assert!(json.contains(CRASHDUMP_MAGIC), "{json}");
        assert!(json.contains("\"version\""), "{json}");
        assert!(json.contains("Received SIGUSR1"), "{json}");
        assert!(json.contains("2026-05-29T12:34:56Z"), "{json}");
        // Per-process fields.
        assert!(json.contains("acceptance_counter"), "{json}");
        assert!(json.contains("<0.42.0>"), "{json}");
        assert!(
            json.contains("987654") || json.contains("987,654"),
            "{json}"
        );
        // A null optional renders explicitly (the sparse process's reductions).
        assert!(json.contains("null"), "{json}");
        // Sections.
        assert!(json.contains("presence"), "{json}");
        assert!(json.contains("peer@host"), "{json}");
        assert!(json.contains("supervisor: child terminated"), "{json}");
    }

    #[test]
    fn read_rejects_non_crashdump_bytes() {
        // Arbitrary CBOR that is not a CrashDump shape: decode fails.
        let mut buf = Vec::new();
        ciborium::into_writer(&vec![1u8, 2, 3], &mut buf).unwrap();
        let err = read_crashdump(buf.as_slice()).unwrap_err();
        assert!(matches!(err, CrashDumpError::Decode(_)), "{err}");
    }

    #[test]
    fn read_rejects_bad_magic() {
        // A CrashDump-shaped value with the wrong magic tag.
        let mut dump = representative_dump();
        dump.magic = "NOT_A_DREAM_DUMP".to_string();
        let mut buf = Vec::new();
        write_crashdump(&dump, &mut buf).unwrap();
        let err = read_crashdump(buf.as_slice()).unwrap_err();
        assert!(matches!(err, CrashDumpError::BadMagic { .. }), "{err}");
    }

    #[test]
    fn read_rejects_future_version() {
        let mut dump = representative_dump();
        dump.version = CRASHDUMP_VERSION + 1;
        let mut buf = Vec::new();
        write_crashdump(&dump, &mut buf).unwrap();
        let err = read_crashdump(buf.as_slice()).unwrap_err();
        assert!(
            matches!(err, CrashDumpError::UnsupportedVersion { found, supported }
                if found == CRASHDUMP_VERSION + 1 && supported == CRASHDUMP_VERSION),
            "{err}"
        );
    }

    #[test]
    fn log_entry_round_trips_to_log_event() {
        let ev = LogEvent::new(
            Level::Warning,
            "careful",
            vec![("k".to_string(), "v".to_string())],
        );
        let entry = LogEntry::from(ev.clone());
        assert_eq!(entry.level, "warning");
        assert_eq!(entry.to_log_event(), Some(ev));
    }

    #[test]
    fn log_entry_with_unknown_level_does_not_reconstruct() {
        let entry = LogEntry {
            level: "bogus".to_string(),
            message: "x".to_string(),
            meta: Vec::new(),
        };
        assert_eq!(entry.to_log_event(), None);
    }

    #[test]
    fn capture_recent_log_mirrors_the_ring_snapshot() {
        let backend = crate::Backend::default();
        backend.emit(LogEvent::new(Level::Info, "dump marker", Vec::new()));
        let snapshot = backend.recent_events();
        let mut dump = CrashDump::new("test", "now", "DREAM test");
        dump.capture_recent_log_from(&backend);

        assert_eq!(dump.recent_log.len(), snapshot.len());
        for (event, entry) in snapshot.iter().zip(dump.recent_log.iter()) {
            assert_eq!(entry.level, event.level.atom_name());
            assert_eq!(entry.message, event.message);
            assert_eq!(entry.meta, event.meta);
        }
    }

    // -------------------------------------------------------------------------
    // OTP text format tests
    // -------------------------------------------------------------------------

    /// `crashdump_to_text` emits the mandatory OTP header and terminator.
    ///
    /// The text format is consumed by `crashdump_viewer:start/1`
    /// (`lib/observer/src/crashdump_viewer.erl`). The parser requires:
    ///
    /// - First line: `=erl_crash_dump:0.5` (the file magic).
    /// - Last content line: `=end` (the `tag_to_atom("end") -> ?ende`
    ///   clause in the parser -- `?ende` is the Erlang macro name; the on-disk
    ///   text is `=end\n`).
    ///
    /// Sources: `erts/emulator/beam/erl_crash_dump.c::do_crash_dump` (header),
    /// `lib/observer/src/crashdump_viewer.erl::tag_to_atom` (terminator).
    #[test]
    fn text_format_has_otp_header_and_terminator() {
        let dump = representative_dump();
        let text = crashdump_to_text(&dump);

        // OTP magic: first line must be `=erl_crash_dump:0.5`.
        let first_line = text.lines().next().unwrap_or("");
        assert_eq!(
            first_line, "=erl_crash_dump:0.5",
            "first line must be the OTP magic header; got: {first_line:?}"
        );

        // OTP terminator: last non-empty line must be `=end`.
        // `crashdump_viewer.erl` tag_to_atom("end") -> ?ende.
        let last_nonempty = text.lines().rfind(|l| !l.is_empty()).unwrap_or("");
        assert_eq!(
            last_nonempty, "=end",
            "last non-empty line must be `=end`; got: {last_nonempty:?}"
        );
    }

    /// `crashdump_to_text` emits at least one `=proc:<Pid>` section for each
    /// process in the dump, and at least one `=mod:<name>` section for each
    /// loaded module.
    ///
    /// Sources: `erts/emulator/beam/break.c::print_process_info` (`=proc:`),
    /// `break.c` module loop (~line 521, `=mod:`).
    #[test]
    fn text_format_has_proc_and_mod_sections() {
        let dump = representative_dump();
        let text = crashdump_to_text(&dump);

        // At least one =proc: section.
        assert!(
            text.contains("=proc:"),
            "text dump must contain at least one =proc: section; got:\n{text}"
        );
        // All process pids appear as section headers.
        for proc in &dump.processes {
            let header = format!("=proc:{}", proc.pid);
            assert!(
                text.contains(&header),
                "expected {header:?} in text dump; got:\n{text}"
            );
        }

        // At least one =mod: section.
        assert!(
            text.contains("=mod:"),
            "text dump must contain at least one =mod: section; got:\n{text}"
        );
        // All module names appear as section headers.
        for module in &dump.modules {
            let header = format!("=mod:{}", module.name);
            assert!(
                text.contains(&header),
                "expected {header:?} in text dump; got:\n{text}"
            );
        }
    }

    /// `crashdump_to_text` emits OTP's field names inside `=proc:`
    /// sections: State, Name (if registered), Spawned as, Current call,
    /// Message queue length, Reductions, Stack+heap.
    ///
    /// Source: `erts/emulator/beam/break.c::print_process_info`.
    #[test]
    fn text_format_proc_fields_are_otp_faithful() {
        let dump = representative_dump();
        let text = crashdump_to_text(&dump);

        // The representative dump has a process with registered_name "acceptance_counter".
        assert!(text.contains("Name: acceptance_counter"), "{text}");
        // Spawned as.
        assert!(text.contains("Spawned as: acceptance:init/1"), "{text}");
        // Current call.
        assert!(text.contains("Current call: acceptance:loop/1"), "{text}");
        // Message queue length.
        assert!(text.contains("Message queue length: 3"), "{text}");
        // Reductions.
        assert!(text.contains("Reductions: 987654"), "{text}");
        // Stack+heap.
        assert!(text.contains("Stack+heap: 2584"), "{text}");
        // DREAM does not track old-gen separately, so no `OldHeap:` line is
        // emitted (the encoder writes it only when an old heap is present;
        // the reader treats its absence as "no old heap", not an error).
        assert!(!text.contains("OldHeap:"), "{text}");
    }

    /// `crashdump_to_text` emits `Current size:` for every `=mod:` section and
    /// `Old size:` only for modules with old (not-yet-purged) code.
    ///
    /// The encoder's `Current size:` is a mandatory per-module line (the field
    /// is a non-optional `u64`), so a module whose size DREAM did not capture
    /// is rendered as `Current size: 0` rather than omitted. `Old size:` stays
    /// optional, so a module without old code emits no `Old size:` line.
    ///
    /// Source: `erts/emulator/beam/break.c` module loop (~line 526).
    #[test]
    fn text_format_mod_section_has_size_fields() {
        let mut dump = CrashDump::new("test", "now", "DREAM test");
        dump.modules = vec![
            ModuleInfo {
                name: "mymod".to_string(),
                current_size_bytes: Some(8192),
                old_size_bytes: Some(4096),
            },
            ModuleInfo {
                name: "nosize".to_string(),
                current_size_bytes: None,
                old_size_bytes: None,
            },
        ];
        let text = crashdump_to_text(&dump);

        assert!(text.contains("=mod:mymod"), "{text}");
        assert!(text.contains("Current size: 8192"), "{text}");
        assert!(text.contains("Old size: 4096"), "{text}");
        assert!(text.contains("=mod:nosize"), "{text}");
        // nosize has no captured size -> `Current size: 0` (the field is
        // mandatory in the OTP format). Only `Old size:` stays optional.
        assert!(text.contains("Current size: 0"), "{text}");
        let old_size_count = text.matches("Old size:").count();
        assert_eq!(
            old_size_count, 1,
            "exactly one Old size line (for mymod); got {old_size_count}"
        );
    }

    /// `crashdump_to_text` on a minimal dump (no processes, no modules)
    /// still produces a valid file with the required header and terminator.
    #[test]
    fn text_format_minimal_dump_is_valid() {
        let dump = CrashDump::new("minimal", "2026-01-01T00:00:00Z", "DREAM test");
        let text = crashdump_to_text(&dump);

        assert!(text.starts_with("=erl_crash_dump:0.5\n"), "{text}");
        assert!(text.contains("Slogan: minimal"), "{text}");
        let last = text.lines().rfind(|l| !l.is_empty()).unwrap_or("");
        assert_eq!(last, "=end", "{text}");
    }

    // -------------------------------------------------------------------------
    // erly-crashdump round-trip: emit_text output must parse without error
    // -------------------------------------------------------------------------

    /// `emit_text` produces OTP text format that `erly_crashdump::from_bytes`
    /// accepts without errors.
    ///
    /// This is the end-to-end round-trip: DREAM emits a text crash dump in the
    /// format understood by OTP's `crashdump_viewer` and third-party readers
    /// like `erly-crashdump`. If erly-crashdump rejects the output, operators
    /// cannot use standard OTP tooling to inspect DREAM crash dumps.
    ///
    /// ## What erly-crashdump requires (from its `parse_header` source)
    ///
    /// The header parser at `erly-crashdump/src/parse/header.rs` treats the
    /// following as mandatory (returns `MissingHeaderField` when absent and the
    /// dump has an `=end` terminator):
    ///
    /// - `Slogan:` -- crash reason.
    /// - `System version:` -- emulator version string.
    /// - `Atoms: N` -- atom table size; must be a valid u32.
    /// - `Calling Thread:` -- the scheduler/thread that triggered the dump.
    ///
    /// `emit_text` always supplies both fields, including an `Atoms: 0`
    /// fallback when the live atom count is unavailable.
    #[cfg(test)]
    mod erly_roundtrip {
        use super::*;

        fn dump_with_atom_count() -> CrashDump {
            let mut d = CrashDump::new(
                "Received SIGUSR1",
                "2026-06-07T00:00:00Z",
                "DREAM 0.5.0 [erts-dream] [64-bit]",
            );
            d.atom_count = Some(42);
            d.processes = vec![ProcessInfo {
                pid: "<0.1.0>".to_string(),
                registered_name: Some("init".to_string()),
                state: "Waiting".to_string(),
                spawned_as: Some("erl_init:start/2".to_string()),
                current_function: Some("init:loop/1".to_string()),
                reductions: Some(1000),
                stack_heap_words: Some(233),
                message_queue_len: Some(0),
            }];
            d.modules = vec![ModuleInfo {
                name: "init".to_string(),
                current_size_bytes: Some(4096),
                old_size_bytes: None,
            }];
            d
        }

        /// The `=atoms` body carries the names, in OTP's descending order.
        ///
        /// `erl_crash_dump.c` writes `=atoms` and then calls `dump_atoms`,
        /// which walks `erts_atom_table` from its last index down, one name
        /// per line. `crashdump_viewer:get_atoms1/4` reads them back numbering
        /// from `Atoms:` down to 1, so the last-admitted atom is the first
        /// line. An empty body left the viewer's atom page blank.
        #[test]
        fn emit_text_writes_the_atom_table_in_otp_order() {
            let mut dump = dump_with_atom_count();
            dump.atom_count = Some(3);
            dump.atoms = vec!["first".into(), "second".into(), "third".into()];

            let text = crashdump_to_text(&dump);
            let body = text
                .split("=atoms\n")
                .nth(1)
                .expect("the =atoms section is present");
            let lines: Vec<&str> = body
                .lines()
                .take_while(|line| !line.starts_with('='))
                .collect();
            assert_eq!(lines, vec!["third", "second", "first"]);

            let cd = erly_crashdump::from_bytes(text.as_bytes())
                .expect("erly-crashdump parses the populated =atoms section");
            let parsed: Vec<&str> = cd.atoms.atoms.iter().map(|a| a.as_str()).collect();
            assert_eq!(parsed, vec!["third", "second", "first"]);
        }

        /// The full round-trip: `emit_text` -> `erly_crashdump::from_bytes`.
        ///
        /// Verifies that erly-crashdump accepts DREAM's output without
        /// returning a hard error (`MissingHeaderField`, `SectionShape`,
        /// etc.), and that the fields that DREAM emits round-trip correctly.
        #[test]
        fn emit_text_round_trips_through_erly_crashdump() {
            let dump = dump_with_atom_count();
            let text = crashdump_to_text(&dump);

            let cd = erly_crashdump::from_bytes(text.as_bytes()).unwrap_or_else(|e| {
                panic!(
                    "erly-crashdump rejected DREAM emit_text output: {e}\n\
                     ---\n{text}\n---"
                )
            });

            // Header fields that DREAM emits must survive the round-trip.
            assert!(
                cd.header.slogan.contains("Received SIGUSR1"),
                "slogan must round-trip; got: {:?}",
                cd.header.slogan
            );
            assert!(
                cd.header.system_version.contains("DREAM 0.5.0"),
                "system_version must round-trip; got: {:?}",
                cd.header.system_version
            );
            assert_eq!(
                cd.header.atom_count, 42,
                "atom_count must round-trip through Atoms: field"
            );

            // The dump must parse as complete (=end marker is present).
            assert!(
                !cd.is_truncated(),
                "DREAM emit_text must produce a complete (non-truncated) dump"
            );
        }

        /// A minimal dump (no atom_count, no processes, no modules) still
        /// round-trips through erly-crashdump.
        ///
        /// When `atom_count` is `None`, `emit_text` emits `Atoms: 0` so the
        /// reader is satisfied.
        #[test]
        fn emit_text_minimal_round_trips_through_erly_crashdump() {
            // Minimal: no atom_count set -> emits Atoms: 0.
            let dump = CrashDump::new(
                "minimal crash",
                "2026-06-07T00:00:00Z",
                "DREAM test [64-bit]",
            );
            let text = crashdump_to_text(&dump);

            let cd = erly_crashdump::from_bytes(text.as_bytes()).unwrap_or_else(|e| {
                panic!(
                    "erly-crashdump rejected minimal DREAM emit_text output: {e}\n\
                     ---\n{text}\n---"
                )
            });

            assert!(
                cd.header.slogan.contains("minimal crash"),
                "minimal dump slogan must round-trip; got: {:?}",
                cd.header.slogan
            );
            assert_eq!(
                cd.header.atom_count, 0,
                "atom_count=None maps to Atoms: 0; got: {}",
                cd.header.atom_count
            );
            assert!(!cd.is_truncated(), "minimal dump must not be truncated");
        }

        /// The `=proc:<Pid>` section round-trips: erly-crashdump parses the
        /// process and recovers the fields DREAM emits (state, registered name,
        /// reductions, heap size, message-queue length).
        #[test]
        fn emit_text_proc_section_round_trips() {
            let dump = dump_with_atom_count();
            let text = crashdump_to_text(&dump);

            let cd = erly_crashdump::from_bytes(text.as_bytes())
                .expect("emit_text must produce erly-parseable output");

            assert_eq!(
                cd.processes.processes.len(),
                1,
                "one process must appear in the erly parse; got {}",
                cd.processes.processes.len()
            );
            let proc = &cd.processes.processes[0];
            assert_eq!(
                proc.registered_name.as_ref().map(|a| a.as_str()),
                Some("init"),
                "registered_name must round-trip via erly; got: {:?}",
                proc.registered_name
            );
            assert_eq!(proc.reductions, Some(1000), "reductions must round-trip");
            assert_eq!(
                proc.heap_total_words,
                Some(233),
                "heap_total_words must round-trip"
            );
            assert_eq!(
                proc.message_queue_length,
                Some(0),
                "message_queue_length must round-trip"
            );
        }

        /// The `=mod:<name>` section round-trips through erly-crashdump.
        #[test]
        fn emit_text_mod_section_round_trips() {
            let dump = dump_with_atom_count();
            let text = crashdump_to_text(&dump);

            let cd = erly_crashdump::from_bytes(text.as_bytes())
                .expect("emit_text must produce erly-parseable output");

            assert_eq!(
                cd.loaded_modules.modules.len(),
                1,
                "one module must appear in the erly parse; got {}",
                cd.loaded_modules.modules.len()
            );
            let module = &cd.loaded_modules.modules[0];
            assert_eq!(
                module.module.as_str(),
                "init",
                "module name must round-trip; got: {:?}",
                module.module
            );
            assert_eq!(
                module.current_code_size, 4096,
                "current_code_size must round-trip"
            );
        }
    }

    // -------------------------------------------------------------------------
    // Producer fidelity: DREAM model -> encoder -> reader round-trip
    // -------------------------------------------------------------------------

    /// The producer path -- DREAM's owned [`CrashDump`] mapped through the erly
    /// builder and `erly_crashdump_encode::encode` -- round-trips: every field
    /// the reader recovers carries the value DREAM put into the model.
    ///
    /// This is the regression fence that replaces the old emitter-vs-encoder
    /// comparison. `emit_text` *is* the encoder now (it builds an
    /// `erly_crashdump::CrashDump` via the producer builder and hands it to
    /// `encode`), so the meaningful proof is no longer "two emitters agree" but
    /// "the encoded text the producer emits parses back to the producer's own
    /// values." When the encoder's input could only come from the reader, this
    /// round-trip was impossible to write; the producer builder closed that gap.
    mod fence {
        use super::*;

        /// `emit_text` output parses cleanly and recovers DREAM's source field
        /// values across the header, processes, modules, ETS, and distribution
        /// sections the producer mapped.
        #[test]
        fn producer_round_trips_through_reader() {
            let dump = representative_dump();
            let text = crashdump_to_text(&dump);
            let cd = erly_crashdump::from_bytes(text.as_bytes())
                .unwrap_or_else(|e| panic!("emit_text output must parse: {e}\n---\n{text}\n---"));

            // Header: the values DREAM supplied survive the round-trip.
            assert_eq!(cd.header.dump_version, "0.5");
            assert_eq!(cd.header.slogan, dump.slogan);
            assert_eq!(cd.header.system_version, dump.system_version);
            assert_eq!(cd.header.atom_count as u64, dump.atom_count.unwrap());
            assert_eq!(cd.header.triggering_thread, "scheduler:1");
            assert!(!cd.is_truncated());

            // Processes: count and populated diagnostic fields.
            assert_eq!(cd.processes.processes.len(), dump.processes.len());
            let p0 = &cd.processes.processes[0];
            let src0 = &dump.processes[0];
            assert_eq!(format!("<0.{}.{}>", p0.pid.id(), p0.pid.serial()), src0.pid);
            assert_eq!(
                p0.registered_name.as_ref().map(|a| a.as_str()),
                src0.registered_name.as_deref()
            );
            assert_eq!(p0.state, ProcessState::Running);
            assert_eq!(
                p0.message_queue_length.map(u64::from),
                src0.message_queue_len
            );
            assert_eq!(p0.reductions, src0.reductions);
            assert_eq!(p0.heap_total_words, src0.stack_heap_words);
            let mfa = p0.spawned_as.as_ref().expect("spawned_as survives");
            assert_eq!(mfa.module.as_str(), "acceptance");
            assert_eq!(mfa.function.as_str(), "init");
            assert!(matches!(mfa.args, MfaArgsKind::Arity(1)));

            // Loaded modules: name + current size from DREAM's ModuleInfo.
            assert_eq!(cd.loaded_modules.modules.len(), dump.modules.len());
            let m = &cd.loaded_modules.modules[0];
            assert_eq!(m.module.as_str(), dump.modules[0].name);
            assert_eq!(
                m.current_code_size,
                dump.modules[0].current_size_bytes.unwrap()
            );

            // ETS: owner, name, object count, and word count round-trip. The
            // encoder emits `Words: memory_bytes / 8`, so the recovered word
            // count (stored back as memory_bytes * 8 by the reader) equals
            // DREAM's source word count times 8.
            assert_eq!(cd.ets_tables.tables.len(), dump.ets_tables.len());
            let t = &cd.ets_tables.tables[0];
            let src_ets = &dump.ets_tables[0];
            assert_eq!(
                t.registered_name.as_ref().map(|a| a.as_str()),
                Some(src_ets.name.as_str())
            );
            assert_eq!(t.table_type, src_ets.table_type);
            assert_eq!(t.size, src_ets.object_count.unwrap());
            assert_eq!(t.memory_bytes, src_ets.words.unwrap() * 8);

            // Distribution: the local node name survives; the visible peer is
            // bucketed by its visibility string.
            let node = dump.node.as_ref().unwrap();
            assert_eq!(
                cd.distribution.local_node.as_ref().map(|n| n.as_str()),
                Some(node.name.as_str())
            );
            assert!(
                cd.distribution
                    .visible_nodes
                    .iter()
                    .any(|n| n.as_str() == node.peers[0].name),
                "visible peer must round-trip"
            );

            // Ports: both `=port:<Id>` blocks parse, and the
            // fields DREAM populated (connected pid, driver name, slot, I/O
            // counters, binary flag) survive the round-trip.
            assert_eq!(
                cd.ports.ports.len(),
                dump.ports.len(),
                "every port block must parse; got {}",
                cd.ports.ports.len()
            );
            let spawn = &cd.ports.ports[0];
            let src_spawn = &dump.ports[0];
            assert_eq!(spawn.port.id(), 3, "port id must round-trip");
            assert_eq!(
                spawn.connected_pid.as_ref().map(fmt_pid_for_test),
                src_spawn.connected_pid.clone(),
                "connected pid must round-trip"
            );
            assert_eq!(spawn.driver, "/bin/cat", "driver name must round-trip");
            assert_eq!(spawn.slot, src_spawn.slot, "slot must round-trip");
            assert_eq!(
                spawn.input_bytes, src_spawn.input_bytes,
                "input bytes must round-trip"
            );
            assert_eq!(
                spawn.output_bytes, src_spawn.output_bytes,
                "output bytes must round-trip"
            );
            assert!(
                spawn.state.flags.contains(&PortFlag::Connected),
                "an owned port carries CONNECTED; got {:?}",
                spawn.state.flags
            );
            assert!(
                spawn.state.flags.contains(&PortFlag::BinaryIo),
                "a binary-mode port carries BINARY_IO; got {:?}",
                spawn.state.flags
            );
            let ram = &cd.ports.ports[1];
            assert_eq!(ram.driver, "ram_file_drv", "ram_file driver round-trips");
            assert!(
                !ram.state.flags.contains(&PortFlag::BinaryIo),
                "a non-binary port must not carry BINARY_IO"
            );

            // The driver line must carry a tag OTP's
            // crashdump_viewer:get_portinfo/2 recognizes ("external process"
            // / "linked-in driver" / "forker process" / ...), else the viewer
            // logs it `unexpected` and drops the driver name. erly's reader
            // keys off the generic `Port controls ` prefix, so the round-trip
            // asserts above cannot catch a mis-tagged head; guard the raw
            // emitted text directly.
            assert!(
                text.contains("Port controls external process: /bin/cat"),
                "port driver line must use a get_portinfo-recognized tag; got:\n{text}"
            );
            assert!(
                !text.contains("Port controls driver:"),
                "the unrecognized `Port controls driver:` tag must not be emitted"
            );

            // Memory: the keys DREAM reports round-trip; the untracked keys are
            // absent (not fabricated as zero).
            let src_mem = dump.memory.as_ref().unwrap();
            assert_eq!(
                cd.memory.processes, src_mem.processes,
                "processes memory must round-trip"
            );
            assert_eq!(cd.memory.code, src_mem.code, "code memory must round-trip");
            assert_eq!(
                cd.memory.total, None,
                "total is honestly absent (DREAM has no full allocator accounting)"
            );
            assert_eq!(cd.memory.system, None, "system memory is honestly absent");
            assert_eq!(cd.memory.binary, None, "binary memory is honestly absent");
            assert_eq!(cd.memory.atom, None, "atom memory is honestly absent");
        }

        /// The erly reader formats a parsed pid back to DREAM's `<0.id.serial>`
        /// display shape so `connected_pid` can be compared to the source
        /// string.
        fn fmt_pid_for_test(pid: &erly_symbols::Pid) -> String {
            format!("<0.{}.{}>", pid.id(), pid.serial())
        }

        /// A `=memory` section with only the keys DREAM tracks still parses,
        /// and the encoder omits the untracked keys entirely (no `total: 0`).
        #[test]
        fn memory_section_omits_untracked_keys() {
            let mut dump = CrashDump::new("x", "now", "DREAM test");
            dump.memory = Some(MemoryStats {
                processes: Some(8_192),
                code: Some(1_024),
                ..MemoryStats::default()
            });
            let text = crashdump_to_text(&dump);

            // The `=memory` section is present with exactly the reported keys.
            assert!(text.contains("=memory\n"), "memory section must render");
            assert!(text.contains("processes: 8192"), "processes line renders");
            assert!(text.contains("code: 1024"), "code line renders");
            assert!(
                !text.contains("total:"),
                "an untracked key must not render as a fabricated zero:\n{text}"
            );
            assert!(!text.contains("system:"), "system must not render");

            let cd =
                erly_crashdump::from_bytes(text.as_bytes()).expect("memory section must parse");
            assert_eq!(cd.memory.processes, Some(8_192));
            assert_eq!(cd.memory.code, Some(1_024));
            assert_eq!(cd.memory.total, None);
        }

        /// A port whose id string is malformed is dropped rather than emitted as
        /// a broken `=port:` heading (no fabrication), and the remaining ports
        /// keep their driver backing aligned.
        #[test]
        fn unparseable_port_id_is_dropped() {
            let mut dump = CrashDump::new("x", "now", "DREAM test");
            dump.ports = vec![
                PortInfo {
                    id: "not-a-port".to_string(),
                    slot: Some(1),
                    connected_pid: Some("<0.1.0>".to_string()),
                    name: Some("dropped".to_string()),
                    binary_mode: false,
                    input_bytes: None,
                    output_bytes: None,
                    queue_bytes: None,
                },
                PortInfo {
                    id: "#Port<dream@host.2>".to_string(),
                    slot: Some(2),
                    connected_pid: Some("<0.1.0>".to_string()),
                    name: Some("kept".to_string()),
                    binary_mode: false,
                    input_bytes: None,
                    output_bytes: None,
                    queue_bytes: None,
                },
            ];
            let text = crashdump_to_text(&dump);
            let cd =
                erly_crashdump::from_bytes(text.as_bytes()).expect("emit_text output must parse");
            assert_eq!(
                cd.ports.ports.len(),
                1,
                "the port with an unparseable id must be dropped"
            );
            assert_eq!(
                cd.ports.ports[0].driver, "kept",
                "the surviving port keeps its own driver name (backing stays aligned)"
            );
        }

        /// A node with no distribution maps to the `=no_distribution` sentinel,
        /// which round-trips as `no_distribution`.
        #[test]
        fn absent_node_round_trips_as_no_distribution() {
            let dump = CrashDump::new("boot crash", "now", "DREAM test");
            assert!(dump.node.is_none());
            let text = crashdump_to_text(&dump);
            let cd =
                erly_crashdump::from_bytes(text.as_bytes()).expect("emit_text output must parse");
            assert!(cd.distribution.no_distribution);
        }

        /// A process whose pid string is malformed is dropped rather than
        /// emitted as a broken `=proc:` section (no fabrication).
        #[test]
        fn unparseable_pid_is_dropped() {
            let mut dump = CrashDump::new("x", "now", "DREAM test");
            dump.processes = vec![ProcessInfo {
                pid: "not-a-pid".to_string(),
                registered_name: None,
                state: "Waiting".to_string(),
                spawned_as: None,
                current_function: None,
                reductions: None,
                stack_heap_words: None,
                message_queue_len: None,
            }];
            let text = crashdump_to_text(&dump);
            let cd =
                erly_crashdump::from_bytes(text.as_bytes()).expect("emit_text output must parse");
            assert!(
                cd.processes.processes.is_empty(),
                "a process with an unparseable pid must not be emitted"
            );
        }
    }
}
