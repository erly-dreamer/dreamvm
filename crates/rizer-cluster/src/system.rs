//! `system` submodule -- node-wide system introspection verbs.
//!
//! Wraps:
//! - `erlang:system_info/1` (single-key-per-call shape)
//! - `erlang:memory/0`
//! - `erlang:statistics/1`
//! - `erlang:nodes/0`
//!
//! ## Design note: single-key-per-call for `system_info`
//!
//! `system_info/1` takes a single key per call. Batching multiple keys
//! into one round trip would require passing an external fun reference
//! (`fun erlang:system_info/1`) as an argument to `lists:map/2`, which
//! depends on `Term::Export` being wire-correct for external fun references.
//! Rather than taking that dependency, `system_info` takes a single
//! `SystemInfoKey` and `Session::system_info` loops N times to assemble
//! a `SystemInfo`. This is the simpler, verifiably-correct choice for v0.1.
//! The scope doc is updated to match.
//!
//! Reference: `erts/preloaded/src/erlang.erl::system_info/1`,
//! `erlang:memory/0`, `erlang:statistics/1`.

use rizer_etf::Term;
use rizer_rpc::{PendingId, Rpc};
use rizer_symbols::Atom;

use crate::{
    ReplyParser,
    error::{ClusterError, ReplyParseError},
    parsers::{
        decode_string, expect_atom, expect_integer, expect_list, expect_nonneg_integer,
        expect_tuple, parse_node_name,
    },
};

use rizer_erldist::DistMessage;
use rizer_symbols::NodeName;

// ---------------------------------------------------------------------------
// SystemInfoKey / SystemInfoValue
// ---------------------------------------------------------------------------

/// A single key for `erlang:system_info/1`.
///
/// Reference: `erts/preloaded/src/erlang.erl::system_info/1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemInfoKey {
    /// System version string.
    SystemVersion,
    /// OTP release string (e.g. `"28"`).
    OtpRelease,
    /// Current number of processes.
    ProcessCount,
    /// Maximum number of processes.
    ProcessLimit,
    /// Current number of ports.
    PortCount,
    /// Maximum number of ports.
    PortLimit,
    /// Number of schedulers.
    Schedulers,
    /// Number of online schedulers.
    SchedulersOnline,
    /// Number of logical processors.
    LogicalProcessors,
    /// Current number of atoms.
    AtomCount,
    /// Maximum number of atoms.
    AtomLimit,
}

impl SystemInfoKey {
    /// The atom name OTP expects for this key.
    pub fn atom_name(self) -> &'static str {
        match self {
            Self::SystemVersion => "system_version",
            Self::OtpRelease => "otp_release",
            Self::ProcessCount => "process_count",
            Self::ProcessLimit => "process_limit",
            Self::PortCount => "port_count",
            Self::PortLimit => "port_limit",
            Self::Schedulers => "schedulers",
            Self::SchedulersOnline => "schedulers_online",
            Self::LogicalProcessors => "logical_processors",
            Self::AtomCount => "atom_count",
            Self::AtomLimit => "atom_limit",
        }
    }
}

/// The typed value returned by `erlang:system_info/1` for a given key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SystemInfoValue {
    /// A string value (system_version, otp_release).
    String(String),
    /// An unsigned integer value (counts, limits, etc.).
    Integer(u64),
}

/// Assembled system info from multiple `system_info` calls.
///
/// All fields are `Option<T>` because `Session::system_info` may be called
/// with a subset of keys.
#[derive(Debug, Clone, Default)]
pub struct SystemInfo {
    /// System version string.
    pub system_version: Option<String>,
    /// OTP release string.
    pub otp_release: Option<String>,
    /// Current number of processes.
    pub process_count: Option<u64>,
    /// Maximum number of processes.
    pub process_limit: Option<u64>,
    /// Current number of ports.
    pub port_count: Option<u64>,
    /// Maximum number of ports.
    pub port_limit: Option<u64>,
    /// Number of schedulers.
    pub schedulers: Option<u64>,
    /// Number of online schedulers.
    pub schedulers_online: Option<u64>,
    /// Number of logical processors.
    pub logical_processors: Option<u64>,
    /// Current number of atoms.
    pub atom_count: Option<u64>,
    /// Maximum number of atoms.
    pub atom_limit: Option<u64>,
}

impl SystemInfo {
    /// Apply a single `(key, value)` pair to this struct.
    pub fn apply(&mut self, key: SystemInfoKey, value: SystemInfoValue) {
        match key {
            SystemInfoKey::SystemVersion => {
                if let SystemInfoValue::String(s) = value {
                    self.system_version = Some(s);
                }
            }
            SystemInfoKey::OtpRelease => {
                if let SystemInfoValue::String(s) = value {
                    self.otp_release = Some(s);
                }
            }
            SystemInfoKey::ProcessCount => {
                if let SystemInfoValue::Integer(n) = value {
                    self.process_count = Some(n);
                }
            }
            SystemInfoKey::ProcessLimit => {
                if let SystemInfoValue::Integer(n) = value {
                    self.process_limit = Some(n);
                }
            }
            SystemInfoKey::PortCount => {
                if let SystemInfoValue::Integer(n) = value {
                    self.port_count = Some(n);
                }
            }
            SystemInfoKey::PortLimit => {
                if let SystemInfoValue::Integer(n) = value {
                    self.port_limit = Some(n);
                }
            }
            SystemInfoKey::Schedulers => {
                if let SystemInfoValue::Integer(n) = value {
                    self.schedulers = Some(n);
                }
            }
            SystemInfoKey::SchedulersOnline => {
                if let SystemInfoValue::Integer(n) = value {
                    self.schedulers_online = Some(n);
                }
            }
            SystemInfoKey::LogicalProcessors => {
                if let SystemInfoValue::Integer(n) = value {
                    self.logical_processors = Some(n);
                }
            }
            SystemInfoKey::AtomCount => {
                if let SystemInfoValue::Integer(n) = value {
                    self.atom_count = Some(n);
                }
            }
            SystemInfoKey::AtomLimit => {
                if let SystemInfoValue::Integer(n) = value {
                    self.atom_limit = Some(n);
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// StatisticsKey / StatisticsValue
// ---------------------------------------------------------------------------

/// A key for `erlang:statistics/1`.
///
/// Reference: `erts/preloaded/src/erlang.erl::statistics/1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatisticsKey {
    /// Total run queue length across all schedulers.
    RunQueue,
    /// `{TotalRuntime, SinceLastCall}` in milliseconds.
    Runtime,
    /// `{TotalWallClock, SinceLastCall}` in milliseconds.
    WallClock,
    /// `{TotalReductions, SinceLastCall}`.
    Reductions,
    /// Per-scheduler wall-clock time (requires `scheduler_wall_time` flag).
    SchedulerWallTime,
    /// Garbage collection statistics `{NumberGCs, WordsReclaimed, 0}`.
    GarbageCollection,
    /// IO statistics `{{input, Bytes}, {output, Bytes}}`.
    Io,
}

impl StatisticsKey {
    /// The atom name OTP expects.
    pub fn atom_name(self) -> &'static str {
        match self {
            Self::RunQueue => "run_queue",
            Self::Runtime => "runtime",
            Self::WallClock => "wall_clock",
            Self::Reductions => "reductions",
            Self::SchedulerWallTime => "scheduler_wall_time",
            Self::GarbageCollection => "garbage_collection",
            Self::Io => "io",
        }
    }
}

/// The typed value of `erlang:statistics/1` for a given key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatisticsValue {
    /// An integer (e.g. `run_queue`).
    Integer(i64),
    /// A 2-tuple of integers `{Total, SinceLastCall}` (e.g. `runtime`, `wall_clock`,
    /// `reductions`).
    Pair(i64, i64),
    /// Garbage collection: `{NumberGCs, WordsReclaimed, 0}`.
    GarbageCollection {
        /// Number of GC runs.
        number_gcs: u64,
        /// Words reclaimed.
        words_reclaimed: u64,
    },
    /// IO statistics: `{{input, Bytes}, {output, Bytes}}`.
    Io {
        /// Bytes received.
        input: u64,
        /// Bytes sent.
        output: u64,
    },
    /// Per-scheduler wall-clock list; raw terms for now.
    ///
    /// OTP returns a list of `{Id, ActiveTime, TotalTime}` tuples when
    /// `scheduler_wall_time` is enabled, or the atom `undefined` when it
    /// is disabled. Exposed as `Vec<Term>` for v0.1 to avoid a complex
    /// inner struct.
    SchedulerWallTime(Vec<Term>),
}

// ---------------------------------------------------------------------------
// MemorySnapshot
// ---------------------------------------------------------------------------

/// Memory snapshot from `erlang:memory/0`.
///
/// All values are in bytes.
/// Reference: `erts/preloaded/src/erlang.erl::memory/0`.
#[derive(Debug, Clone, Default)]
pub struct MemorySnapshot {
    /// Total memory used.
    pub total: Option<u64>,
    /// Memory used by processes.
    pub processes: Option<u64>,
    /// Memory used by processes (used portion).
    pub processes_used: Option<u64>,
    /// Memory used by the system.
    pub system: Option<u64>,
    /// Memory used by atoms.
    pub atom: Option<u64>,
    /// Memory used by atoms (used portion).
    pub atom_used: Option<u64>,
    /// Memory used by binaries.
    pub binary: Option<u64>,
    /// Memory used by code.
    pub code: Option<u64>,
    /// Memory used by ETS tables.
    pub ets: Option<u64>,
}

// ---------------------------------------------------------------------------
// Public verb functions
// ---------------------------------------------------------------------------

/// Build a request for `erlang:system_info/1` with a single key.
///
/// Single-key-per-call design: see module doc for rationale.
/// `Session::system_info` assembles results from N calls into `SystemInfo`.
///
/// Reference: `erts/preloaded/src/erlang.erl::system_info/1`.
pub fn system_info(
    rpc: &mut Rpc,
    key: SystemInfoKey,
) -> Result<(PendingId, DistMessage, ReplyParser<SystemInfoValue>), ClusterError> {
    let erlang = known_atom("erlang");
    let system_info_f = known_atom("system_info");
    let args = Term::List {
        elements: vec![Term::Atom(known_atom(key.atom_name()))],
        tail: Box::new(Term::Nil),
    };
    let (id, msg) = rpc.call(erlang, system_info_f, args);
    let parser = ReplyParser::new(move |t| parse_system_info_value(t, key));
    Ok((id, msg, parser))
}

fn parse_system_info_value(
    t: Term,
    key: SystemInfoKey,
) -> Result<SystemInfoValue, ReplyParseError> {
    match key {
        SystemInfoKey::SystemVersion | SystemInfoKey::OtpRelease => {
            let s = decode_string(&t, "system_info string")?;
            Ok(SystemInfoValue::String(s))
        }
        SystemInfoKey::ProcessCount
        | SystemInfoKey::ProcessLimit
        | SystemInfoKey::PortCount
        | SystemInfoKey::PortLimit
        | SystemInfoKey::Schedulers
        | SystemInfoKey::SchedulersOnline
        | SystemInfoKey::LogicalProcessors
        | SystemInfoKey::AtomCount
        | SystemInfoKey::AtomLimit => {
            let n = expect_nonneg_integer(&t, "system_info integer")?;
            Ok(SystemInfoValue::Integer(n))
        }
    }
}

/// Build a request for `erlang:memory/0`.
///
/// Reply is a proplist `[{atom, non_neg_integer}]`.
/// Reference: `erts/preloaded/src/erlang.erl::memory/0`.
pub fn memory(
    rpc: &mut Rpc,
) -> Result<(PendingId, DistMessage, ReplyParser<MemorySnapshot>), ClusterError> {
    let erlang = known_atom("erlang");
    let memory_f = known_atom("memory");
    let (id, msg) = rpc.call(erlang, memory_f, Term::Nil);
    let parser = ReplyParser::new(parse_memory);
    Ok((id, msg, parser))
}

fn parse_memory(t: Term) -> Result<MemorySnapshot, ReplyParseError> {
    let items = expect_list(&t, "memory reply")?;
    let mut snap = MemorySnapshot::default();
    for item in items {
        let elems = expect_tuple(item, 2, "memory proplist entry")?;
        let key = expect_atom(&elems[0], "memory key")?;
        let val = expect_nonneg_integer(&elems[1], "memory value")?;
        match key.as_str() {
            "total" => snap.total = Some(val),
            "processes" => snap.processes = Some(val),
            "processes_used" => snap.processes_used = Some(val),
            "system" => snap.system = Some(val),
            "atom" => snap.atom = Some(val),
            "atom_used" => snap.atom_used = Some(val),
            "binary" => snap.binary = Some(val),
            "code" => snap.code = Some(val),
            "ets" => snap.ets = Some(val),
            _ => {} // Unknown keys silently ignored.
        }
    }
    Ok(snap)
}

/// Build a request for `erlang:statistics/1`.
///
/// Reference: `erts/preloaded/src/erlang.erl::statistics/1`.
pub fn statistics(
    rpc: &mut Rpc,
    key: StatisticsKey,
) -> Result<(PendingId, DistMessage, ReplyParser<StatisticsValue>), ClusterError> {
    let erlang = known_atom("erlang");
    let statistics_f = known_atom("statistics");
    let args = Term::List {
        elements: vec![Term::Atom(known_atom(key.atom_name()))],
        tail: Box::new(Term::Nil),
    };
    let (id, msg) = rpc.call(erlang, statistics_f, args);
    let parser = ReplyParser::new(move |t| parse_statistics_value(t, key));
    Ok((id, msg, parser))
}

fn parse_statistics_value(t: Term, key: StatisticsKey) -> Result<StatisticsValue, ReplyParseError> {
    match key {
        StatisticsKey::RunQueue => {
            let n = expect_integer(&t, "statistics run_queue")?;
            Ok(StatisticsValue::Integer(n))
        }
        StatisticsKey::Runtime | StatisticsKey::WallClock | StatisticsKey::Reductions => {
            let elems = expect_tuple(&t, 2, "statistics pair")?;
            let a = expect_integer(&elems[0], "statistics pair first")?;
            let b = expect_integer(&elems[1], "statistics pair second")?;
            Ok(StatisticsValue::Pair(a, b))
        }
        StatisticsKey::GarbageCollection => {
            let elems = expect_tuple(&t, 3, "statistics garbage_collection")?;
            let ngcs = expect_nonneg_integer(&elems[0], "statistics gc count")?;
            let words = expect_nonneg_integer(&elems[1], "statistics gc words")?;
            Ok(StatisticsValue::GarbageCollection {
                number_gcs: ngcs,
                words_reclaimed: words,
            })
        }
        StatisticsKey::Io => {
            let elems = expect_tuple(&t, 2, "statistics io")?;
            let input_tuple = expect_tuple(&elems[0], 2, "statistics io input")?;
            let output_tuple = expect_tuple(&elems[1], 2, "statistics io output")?;
            let input = expect_nonneg_integer(&input_tuple[1], "statistics io input bytes")?;
            let output = expect_nonneg_integer(&output_tuple[1], "statistics io output bytes")?;
            Ok(StatisticsValue::Io { input, output })
        }
        StatisticsKey::SchedulerWallTime => {
            // Either the atom `undefined` (disabled) or a list of
            // `{Id, ActiveTime, TotalTime}` tuples.
            match t {
                Term::Atom(ref a) if a.as_str() == "undefined" => {
                    Ok(StatisticsValue::SchedulerWallTime(Vec::new()))
                }
                _ => {
                    let items = expect_list(&t, "scheduler_wall_time list")?;
                    Ok(StatisticsValue::SchedulerWallTime(
                        items.iter().map(|i| (*i).clone()).collect(),
                    ))
                }
            }
        }
    }
}

/// Build a request for `erlang:system_info(schedulers_online)`.
///
/// Convenience wrapper over `system_info(SystemInfoKey::SchedulersOnline)`.
/// Reference: `erts/preloaded/src/erlang.erl::system_info/1`.
pub fn schedulers_online(
    rpc: &mut Rpc,
) -> Result<(PendingId, DistMessage, ReplyParser<u32>), ClusterError> {
    let erlang = known_atom("erlang");
    let system_info_f = known_atom("system_info");
    let args = Term::List {
        elements: vec![Term::Atom(known_atom("schedulers_online"))],
        tail: Box::new(Term::Nil),
    };
    let (id, msg) = rpc.call(erlang, system_info_f, args);
    let parser = ReplyParser::new(|t| {
        let n = expect_nonneg_integer(&t, "schedulers_online reply")?;
        if n > u32::MAX as u64 {
            return Err(ReplyParseError::UnexpectedShape {
                context: "schedulers_online reply",
                got: crate::error::TermDescription::Integer,
            });
        }
        Ok(n as u32)
    });
    Ok((id, msg, parser))
}

/// Build a request for `erlang:nodes/0`.
///
/// Reply is a list of node name atoms.
/// Reference: `erts/preloaded/src/erlang.erl::nodes/0`.
pub fn nodes(
    rpc: &mut Rpc,
) -> Result<(PendingId, DistMessage, ReplyParser<Vec<NodeName>>), ClusterError> {
    let erlang = known_atom("erlang");
    let nodes_f = known_atom("nodes");
    let (id, msg) = rpc.call(erlang, nodes_f, Term::Nil);
    let parser = ReplyParser::new(parse_nodes);
    Ok((id, msg, parser))
}

fn parse_nodes(t: Term) -> Result<Vec<NodeName>, ReplyParseError> {
    let items = expect_list(&t, "nodes reply")?;
    let mut names = Vec::with_capacity(items.len());
    for item in items {
        names.push(parse_node_name(item, "nodes item")?);
    }
    Ok(names)
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn known_atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("statically-known atom fits the OTP cap")
}
