//! The DREAM CBOR crashdump: a self-describing, versioned snapshot of VM state
//! captured on a fatal fault, plus its writer and reader.
//!
//! ## Why CBOR (not OTP's text `erl_crash.dump`)
//!
//! OTP writes a human-readable text crash dump (`erts/emulator/beam/break.c`
//! / `erl_crash_dump.c`). DREAM instead serialises a structured [`CrashDump`]
//! to CBOR (RFC 8949) and ships a `dream crashdump <file>` reader that renders
//! it back to pretty JSON for operators. CBOR keeps the on-disk dump compact
//! and machine-readable while the JSON view stays operator-friendly; the schema
//! is versioned so the reader can detect and reject incompatible formats.
//!
//! The *content* deliberately mirrors what OTP captures so the dump is familiar
//! to anyone who has read an `erl_crash.dump`. Each mirrored field cites the
//! OTP source (the crash-dump guide `erts/doc/guides/crash_dump.md` and the
//! writer `erts/emulator/beam/erl_crash_dump.c`).
//!
//! ## What is captured today vs deferred
//!
//! The crashdump *model* is complete: it expresses the full OTP-equivalent
//! field set. What a live capture path can *populate* today is bounded by the
//! VM-state introspection surface reachable from this crate (layer 7), which
//! may not depend upward on the scheduler / process-table / ETS / distribution
//! crates. The single piece reachable from here without new plumbing is the
//! log ring buffer ([`crate::backend::recent_events`]). Every other section is
//! modelled as optional and is populated by whichever crate owns the relevant
//! state once it grows a snapshot accessor (see the field docs and the scope
//! doc `docs/crates/dreamvm-logging.md` for the per-field engineering reason).
//! Fields are never fabricated: an unpopulated section serialises as absent or
//! empty, and the reader renders it as `null` / `[]` so the gap is explicit.
//!
//! ## Schema versioning
//!
//! Every dump carries a magic tag ([`CRASHDUMP_MAGIC`]) and a schema version
//! ([`CRASHDUMP_VERSION`]). [`read_crashdump`] rejects a dump whose magic does
//! not match (not a DREAM crashdump) or whose version it does not understand
//! (forward-incompatible). Bumping the schema in a breaking way bumps the
//! version; the reader's accepted-version check is the single gate.

use std::io::{Read, Write};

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
    /// The bytes decoded but the magic tag is not [`CRASHDUMP_MAGIC`] -- the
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
/// Mirrors the section set of an OTP `erl_crash.dump`
/// (`erts/doc/guides/crash_dump.md`): general info (slogan, time, version,
/// atom count), schedulers, processes, loaded modules, ETS tables, and
/// distribution. The shapes are DREAM-native (CBOR/serde, not OTP text), but
/// the field semantics follow OTP so the dump reads familiarly.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CrashDump {
    /// Magic tag; always [`CRASHDUMP_MAGIC`] for a DREAM crashdump.
    pub magic: String,
    /// Schema version; [`CRASHDUMP_VERSION`] at write time.
    pub version: u32,
    /// The crash reason / slogan.
    ///
    /// OTP `Slogan: <reason>` (`crash_dump.md` "Reasons for Crash Dumps"): for
    /// an explicit `erlang:halt/1` it is the halt string, otherwise an
    /// emulator/kernel-generated description.
    pub slogan: String,
    /// ISO-8601-ish creation timestamp of the dump (caller-supplied; this
    /// crate does not reach for a clock so the value is reproducible in tests
    /// and chosen by the capture site).
    ///
    /// OTP "The creation time for the dump" (`crash_dump.md` General
    /// Information).
    pub created: String,
    /// The DREAM/system version string of the node that dumped.
    ///
    /// OTP "The system version of the node" (`crash_dump.md` General
    /// Information).
    pub system_version: String,
    /// The number of atoms interned at dump time, if reachable.
    ///
    /// OTP `Atoms: <number>` (`crash_dump.md` "Number of Atoms"). Optional: the
    /// global atom-table count lives in `dreamvm-atom-table` (layer 4) and is
    /// surfaced through the running `Vm`; the capture site that holds the `Vm`
    /// populates it. Absent (serialised as null) when not captured.
    pub atom_count: Option<u64>,
    /// Node / distribution info, if the node was alive.
    ///
    /// OTP "Distribution Information" (`crash_dump.md`). `None` mirrors OTP's
    /// `no_distribution` when the node was not distributed; the live-connection
    /// detail needs a `dreamvm-node` snapshot accessor (see [`NodeInfo`]).
    pub node: Option<NodeInfo>,
    /// Per-scheduler snapshot.
    ///
    /// OTP "Scheduler Information" `=scheduler:id` (`crash_dump.md`). Empty
    /// until `dreamvm-sched` grows a snapshot accessor; modelled, not
    /// fabricated.
    #[serde(default)]
    pub schedulers: Vec<SchedulerInfo>,
    /// Per-process snapshot.
    ///
    /// OTP "Process Information" `=proc:<pid>` (`crash_dump.md`). Empty until
    /// the process table (in `dreamvm-process` / the scheduler) grows a
    /// snapshot accessor reachable from the capture site.
    #[serde(default)]
    pub processes: Vec<ProcessInfo>,
    /// Loaded-module summary.
    ///
    /// OTP "Loaded Module Information" `=mod:<module_name>` (`crash_dump.md`).
    /// Empty until the code server / VM module index grows a snapshot
    /// accessor.
    #[serde(default)]
    pub modules: Vec<ModuleInfo>,
    /// ETS table summary.
    ///
    /// OTP "ETS Tables" `=ets:<owner>` (`crash_dump.md`). Empty until the ETS
    /// registry grows a snapshot accessor reachable from the capture site.
    #[serde(default)]
    pub ets_tables: Vec<EtsTableInfo>,
    /// The tail of the in-memory log ring buffer.
    ///
    /// This is the one section reachable from `dreamvm-logging` today, via
    /// [`crate::backend::recent_events`]. Not an OTP crash-dump section (OTP's
    /// equivalent is the SASL log on disk), but the most operationally useful
    /// content DREAM can capture without cross-crate plumbing -- the recent
    /// log lines leading up to the fault.
    #[serde(default)]
    pub recent_log: Vec<LogEntry>,
}

impl CrashDump {
    /// Construct a crashdump with the current magic + version and the supplied
    /// general-information fields, all sections empty.
    ///
    /// Sections are populated by the capture site as their owning crates expose
    /// snapshot accessors; this constructor stamps the self-describing header so
    /// callers never forget the magic/version.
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
            atom_count: None,
            node: None,
            schedulers: Vec::new(),
            processes: Vec::new(),
            modules: Vec::new(),
            ets_tables: Vec::new(),
            recent_log: Vec::new(),
        }
    }

    /// Fill [`CrashDump::recent_log`] from the live log ring buffer
    /// ([`crate::backend::recent_events`]). The one section this crate can
    /// capture today without cross-crate introspection plumbing.
    pub fn capture_recent_log(&mut self) {
        self.recent_log = crate::backend::recent_events()
            .into_iter()
            .map(LogEntry::from)
            .collect();
    }
}

/// Node / distribution snapshot.
///
/// OTP "Distribution Information" (`crash_dump.md`): `=node:<node_name>`, the
/// per-peer `=visible_node` / `=hidden_node` / `=not_connected` entries with
/// `Name`, `Controller`, and `Creation`.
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
/// OTP "Distribution Information" per-node fields (`crash_dump.md`): `Name`,
/// `Creation`, and connection visibility.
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
/// OTP "Scheduler Information" (`crash_dump.md` `=scheduler:id`): the scheduler
/// id, what it was running, and its run-queue stats.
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
/// OTP "Process Information" (`crash_dump.md` `=proc:<pid>`): the load-bearing
/// fields an operator reads first -- pid, registered name, state, the entry
/// point, current function, reductions, stack+heap size, message-queue length.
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
/// OTP "Loaded Module Information" (`crash_dump.md` `=mod:<module_name>`): the
/// module name and current code size in bytes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModuleInfo {
    /// The module name (OTP `=mod:<module_name>`).
    pub name: String,
    /// Current code size in bytes, if known (OTP "Current size").
    pub current_size_bytes: Option<u64>,
    /// Old (not-yet-purged) code size in bytes, if any (OTP "Old size").
    pub old_size_bytes: Option<u64>,
}

/// ETS table summary.
///
/// OTP "ETS Tables" (`crash_dump.md` `=ets:<owner>`): the owner pid, table
/// name/id, type, object count, and memory words.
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
/// dep). Any I/O or serialisation failure is returned as a string so the
/// fatal-fault writer can log it without a heavyweight error type on the path.
pub fn write_crashdump<W: Write>(dump: &CrashDump, w: W) -> Result<(), String> {
    ciborium::into_writer(dump, w).map_err(|e| format!("crashdump CBOR encode failed: {e}"))
}

/// Read a [`CrashDump`] back from CBOR on `r`, validating the magic tag and
/// schema version.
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
/// This is what `dream crashdump <file>` prints. Serialisation of a plain data
/// model to JSON cannot fail in practice; on the impossible error a diagnostic
/// JSON object is returned rather than panicking on the reader path.
pub fn crashdump_to_json(dump: &CrashDump) -> String {
    serde_json::to_string_pretty(dump)
        .unwrap_or_else(|e| format!("{{\"error\":\"crashdump JSON render failed: {e}\"}}"))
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
        // `capture_recent_log` must read `backend::recent_events()` and map each
        // `LogEvent` to a `LogEntry` faithfully. We assert the mapping against
        // the live ring snapshot directly rather than emitting a fresh marker:
        // the backend ring is process-global and `backend::emit` fires the
        // `tracing` bridge, which would add `event!` callsite traffic that
        // races a separate thread-local-subscriber capture test in `backend`.
        // Mapping fidelity is the logic under test here; the ring-push path is
        // covered by `backend::tests::emit_appends_to_ring`.
        let snapshot = crate::backend::recent_events();
        let mut dump = CrashDump::new("test", "now", "DREAM test");
        dump.capture_recent_log();

        // The capture is taken slightly after the snapshot, so it may contain
        // additional events appended by concurrent test binaries; it must at
        // least be a faithful superset-tail of the events present at snapshot
        // time. Assert the mapping is exact for the snapshot's events.
        assert!(
            dump.recent_log.len() >= snapshot.len(),
            "capture should hold at least the snapshot's events"
        );
        for (event, entry) in snapshot.iter().zip(dump.recent_log.iter()) {
            assert_eq!(entry.level, event.level.atom_name());
            assert_eq!(entry.message, event.message);
            assert_eq!(entry.meta, event.meta);
        }
    }
}
