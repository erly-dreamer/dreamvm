//! Pure structured CBOR crashdump and simulation reproducer schema types.
//!
//! These owned, versioned schema types let VM runtimes and postmortem tools
//! exchange CBOR crashdumps and `.sim.cbor` counterexample bundles without
//! pulling `memmap2` or the text-format reader.

use std::io::{Read, Write};

use serde::{Deserialize, Serialize};

pub use crate::sim_reproducer::{
    SIM_REPRODUCER_SCHEMA_VERSION, SimCounterexampleArtifact, SimFaultEntry, SimReproducer,
    read_sim_reproducer, write_sim_reproducer,
};

/// The magic tag identifying a DREAM CBOR crashdump. The reader decodes the
/// whole [`CrashDump`] first, then rejects the decoded value unless this tag
/// matches ([`CrashDumpError::BadMagic`]) rather than interpreting the file
/// further.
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
    /// Creation time of the dump as the capture site formats it; this crate
    /// does not reach for a clock, so the value is reproducible in tests.
    /// Crash dumps use C `ctime()` text, as OTP's `erl_crash_dump.c` does
    /// (`Mon Nov 30 19:35:40 2026`).
    ///
    /// OTP "The creation time for the dump".
    pub created: String,
    /// The DREAM/system version string of the node that dumped.
    ///
    /// OTP "The system version of the node".
    pub system_version: String,
    /// The thread that initiated capture, using OTP's `Calling Thread` value.
    #[serde(default)]
    pub triggering_thread: Option<String>,
    /// The number of atoms interned at dump time, when captured.
    ///
    /// OTP `Atoms: <number>`. Absent (serialized as null) when the capture site
    /// cannot obtain it.
    pub atom_count: Option<u64>,
    /// The atom-table names interned at dump time, in that VM's admission
    /// order.
    #[serde(default)]
    pub atoms: Vec<String>,
    /// Node / distribution info, if the node was alive.
    pub node: Option<NodeInfo>,
    /// Per-scheduler snapshot.
    #[serde(default)]
    pub schedulers: Vec<SchedulerInfo>,
    /// The number of live processes at dump time, when captured. `processes`
    /// holds fewer entries when the capture bounded it.
    #[serde(default)]
    pub process_count: Option<u64>,
    /// Per-process snapshot.
    #[serde(default)]
    pub processes: Vec<ProcessInfo>,
    /// Loaded-module summary.
    #[serde(default)]
    pub modules: Vec<ModuleInfo>,
    /// ETS table summary.
    #[serde(default)]
    pub ets_tables: Vec<EtsTableInfo>,
    /// Per-port snapshot.
    #[serde(default)]
    pub ports: Vec<PortInfo>,
    /// VM memory totals.
    pub memory: Option<MemoryStats>,
    /// The tail of the in-memory log ring buffer.
    #[serde(default)]
    pub recent_log: Vec<LogEntry>,
    /// The native build manifest.
    #[serde(default)]
    pub build_info: Option<BuildInfoSection>,
    /// Collection preface: how the snapshot was collected (`live | sim_deterministic`),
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
    /// Stack frames with tail-call history.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shadow_stacks: Vec<ShadowStackEntry>,
    /// Explicit `{dreamvm_truncated, Reason, OmittedBytes}` markers emitted during capture.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub truncations: Vec<TruncationMarker>,
    /// Optional sandboxed-isolate forensic section, partitioned to the
    /// owning isolate and redacting heap/stack/dictionary/mailbox details to `"<redacted>"`
    /// for processes with `process_flag(sensitive, true)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolate_forensics: Option<IsolateForensicsSection>,
}

/// Partitioned forensic metadata for a single process in an isolate crashdump.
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

/// Forensic summary for one isolate embedded in [`CrashDump`].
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
            process_count: None,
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
}

/// Node / distribution snapshot.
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
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SchedulerInfo {
    /// Scheduler identifier (OTP `=scheduler:id`).
    pub id: u32,
    /// The pid of the process currently running on this scheduler, if any
    /// (OTP "Current Process").
    pub current_process: Option<String>,
    /// Number of processes in this scheduler's run queue (OTP "Run Queue").
    pub run_queue_len: Option<u64>,
    /// Reductions completed on this scheduler, when captured.
    #[serde(default)]
    pub reductions: Option<u64>,
    /// Process turns completed on this scheduler, when captured.
    #[serde(default)]
    pub turns: Option<u64>,
}

/// Per-process snapshot.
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
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NativeCrateEntry {
    /// The crate name (e.g. `ex_tokenize_native`).
    pub name: String,
    /// The dependency source spec (a version or path).
    pub source: String,
    /// Whether the assembly manifest selected DREAM's Rustler source shim for
    /// this crate.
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

/// The native build manifest embedded in a CBOR crashdump.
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
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PortInfo {
    /// The port identifier, as its `erly_symbols::Port` display form
    /// `#Port<node.id>` (OTP `=port:<Id>` heading).
    pub id: String,
    /// The port's table slot (OTP "Slot").
    pub slot: Option<u64>,
    /// The connected (owning) process, as a pid display string (OTP
    /// "Connected").
    pub connected_pid: Option<String>,
    /// The driver / program name the port controls.
    pub name: Option<String>,
    /// Whether the port delivers binary payloads.
    pub binary_mode: bool,
    /// Bytes the port has delivered up to Erlang.
    pub input_bytes: Option<u64>,
    /// Bytes Erlang has written to the port.
    pub output_bytes: Option<u64>,
    /// Bytes queued but not yet flushed.
    pub queue_bytes: Option<u64>,
}

/// VM memory totals for the `=memory` section.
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

/// Serialise a [`CrashDump`] to CBOR (RFC 8949) on `w`, then flush `w`.
///
/// # Errors
///
/// Any I/O or serialisation failure is returned as a `String` so the
/// fatal-fault writer can log it without a heavyweight error type on the path.
pub fn write_crashdump<W: Write>(dump: &CrashDump, mut w: W) -> Result<(), String> {
    ciborium::into_writer(dump, &mut w)
        .map_err(|e| format!("crashdump CBOR encode failed: {e}"))?;
    w.flush()
        .map_err(|e| format!("crashdump CBOR flush failed: {e}"))
}

/// Read one complete CBOR crashdump from `r` through EOF, validating the
/// magic tag and schema version.
///
/// # Errors
///
/// Rejects a file that is not a DREAM crashdump ([`CrashDumpError::BadMagic`])
/// or one written by a newer, incompatible schema
/// ([`CrashDumpError::UnsupportedVersion`]). Trailing bytes and I/O failures
/// are reported as [`CrashDumpError::Decode`].
pub fn read_crashdump<R: Read>(mut r: R) -> Result<CrashDump, CrashDumpError> {
    let dump: CrashDump =
        ciborium::from_reader(&mut r).map_err(|e| CrashDumpError::Decode(e.to_string()))?;
    if dump.magic != CRASHDUMP_MAGIC {
        return Err(CrashDumpError::BadMagic { found: dump.magic });
    }
    if dump.version > CRASHDUMP_VERSION {
        return Err(CrashDumpError::UnsupportedVersion {
            found: dump.version,
            supported: CRASHDUMP_VERSION,
        });
    }
    match r.read_exact(&mut [0]) {
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Ok(dump),
        Err(e) => Err(CrashDumpError::Decode(e.to_string())),
        Ok(()) => Err(CrashDumpError::Decode(
            "trailing bytes after crashdump".into(),
        )),
    }
}

/// Tiered query granularity shared across `dreamvm:snapshot/1`, `dreamvm inspect crashdump query`, and `dreamvm mcp`.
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

/// Epistemic collection metadata supplied by live snapshot producers.
///
/// Optional in the schema: a crashdump written without live collection
/// handles (see [`CrashDump::new`]) carries no preface at all.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotPreface {
    /// `"live"` for a VM sampled on real time while it runs, so sections
    /// taken moments apart may disagree, or `"sim_deterministic"` for a VM
    /// on simulated time.
    pub collection_mode: String,
    /// `"summary" | "section" | "full"`.
    pub tier: String,
    /// Correlated `IncidentId` when triggered by a crash/incident.
    #[serde(default)]
    pub incident_id: Option<u64>,
    /// Per-scheduler `FlightRing` coverage bounds.
    #[serde(default)]
    pub flight_ring_coverage: Vec<FlightRingCoverage>,
    /// Number of truncation markers recorded in [`CrashDump::truncations`].
    /// A single cap can omit a whole range while contributing one marker.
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

/// Serializable tail-call history for one process.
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
    /// Omission magnitude. The reason identifies whether this is a byte
    /// count, a byte estimate, or an item count.
    pub omitted_bytes: u64,
}

/// Retain at most `max_bytes` of UTF-8 diagnostic text on a character
/// boundary. The separate [`TruncationMarker`] reports any omitted bytes.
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
    (input[..cut].to_owned(), Some(marker))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{self, BufWriter, Write};

    struct FailsOnWrite;

    impl Write for FailsOnWrite {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("disk full"))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn buffered_delivery_errors_reach_the_caller() {
        let dump = CrashDump::new("test", "", "");
        let error = write_crashdump(&dump, BufWriter::new(FailsOnWrite)).unwrap_err();
        assert!(error.contains("disk full"));
    }

    #[test]
    fn cbor_reader_requires_one_complete_artifact() {
        let dump = CrashDump::new("test", "", "");
        let mut bytes = Vec::new();
        write_crashdump(&dump, &mut bytes).unwrap();
        assert!(read_crashdump(bytes.as_slice()).is_ok());
        bytes.push(0xf6);
        assert!(read_crashdump(bytes.as_slice()).is_err());
    }

    #[test]
    fn returned_diagnostic_text_fits_its_byte_budget() {
        let (text, marker) = truncate_diagnostic_str("aébc", 2, "budget");
        assert_eq!(text, "a");
        assert_eq!(marker.unwrap().omitted_bytes, 4);
    }
}
