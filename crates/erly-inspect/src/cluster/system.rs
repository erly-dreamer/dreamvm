//! `system` submodule: node-wide system introspection verbs.
//!
//! Wraps:
//! - `erlang:system_info/1` (single-key-per-call shape)
//! - `erlang:system_flag/2`
//! - `erlang:memory/0`
//! - `erlang:statistics/1`
//! - `erlang:nodes/0`
//! - `erlang:nodes/1` (filtered form)
//!
//! `system_info`, `system_flag`, `memory`, `statistics`, and
//! `nodes(Filter)` delegate to the `system_info` module so the wire
//! shape lives in one place. `nodes/0` and `nodes(connected)` stay
//! cluster-local.
//!
//! Reference: `erts/preloaded/src/erlang.erl`.

use crate::deps::erly_rpc::{PendingId, Rpc};
use crate::system_info::{
    SystemInfoError, encode_memory_call, encode_nodes_filtered_call, encode_statistics_call,
    encode_system_flag_call, encode_system_info_call, parse_memory_reply, parse_nodes_reply,
    parse_statistics_reply, parse_system_flag_reply, parse_system_info_reply,
};
use erly_etf::Term;
use erly_symbols::{Atom, NodeName};

use crate::cluster::{
    ReplyParser,
    error::{ClusterError, ReplyParseError, TermDescription},
    parsers::{expect_list, parse_node_name},
};

use crate::deps::erly_erldist::DistMessage;

// ---------------------------------------------------------------------------
// Types re-exported from `crate::system_info` (per ADR 0017)
// ---------------------------------------------------------------------------

/// The closed `SystemInfoKey` enum, the OTP system-info key set owned by
/// the `system_info` module.
pub use crate::system_info::SystemInfoKey;

/// Typed value union per `SystemInfoKey`.
///
/// Carries variants for typed enumerations (`EmuFlavor`, `BuildKind`,
/// `TimeOffset`, `TimeWarpMode`), booleans, signed integers
/// (`Integer(i64)`, for `Creation` and `StartTime` keys that carry
/// signed values), unsigned integers (`UnsignedInteger(u64)`), the
/// `LogicalProcessors(Option<u32>)` shape, and heap-size lists.
pub use crate::system_info::SystemInfoValue;

/// Assembled `SystemInfo` struct keyed by `SystemInfoKey`.
pub use crate::system_info::SystemInfo;

pub use crate::system_info::{
    BuildKind, EmuFlavor, MemorySnapshot, NodeFilter, NodeInfo, NodeTypeInfo, SchedulerWallTime,
    StatisticsKey, StatisticsValue, SystemFlag, SystemFlagPrevious, TimeOffset, TimeWarpMode,
};

// ---------------------------------------------------------------------------
// Public verb functions
// ---------------------------------------------------------------------------

/// Build a request for `erlang:system_info(Key)` (one key).
pub fn system_info(
    rpc: &mut Rpc,
    key: SystemInfoKey,
) -> Result<(PendingId, DistMessage, ReplyParser<SystemInfoValue>), ClusterError> {
    let env = encode_system_info_call(key.clone());
    let label = env.label;
    let (id, msg) = rpc.call(env.module, env.function, env.args);
    let parser = ReplyParser::new(move |t| {
        parse_system_info_reply(t, key, label)
            .map_err(|e| reply_parse_error_from_system_info(e, label))
    });
    Ok((id, msg, parser))
}

/// Build a request for `erlang:memory/0`.
pub fn memory(
    rpc: &mut Rpc,
) -> Result<(PendingId, DistMessage, ReplyParser<MemorySnapshot>), ClusterError> {
    let env = encode_memory_call();
    let label = env.label;
    let (id, msg) = rpc.call(env.module, env.function, env.args);
    let parser = ReplyParser::new(move |t| {
        parse_memory_reply(t, label).map_err(|e| reply_parse_error_from_system_info(e, label))
    });
    Ok((id, msg, parser))
}

/// Build a request for `erlang:statistics(Key)`.
pub fn statistics(
    rpc: &mut Rpc,
    key: StatisticsKey,
) -> Result<(PendingId, DistMessage, ReplyParser<StatisticsValue>), ClusterError> {
    let env = encode_statistics_call(key);
    let label = env.label;
    let (id, msg) = rpc.call(env.module, env.function, env.args);
    let parser = ReplyParser::new(move |t| {
        parse_statistics_reply(t, key, label)
            .map_err(|e| reply_parse_error_from_system_info(e, label))
    });
    Ok((id, msg, parser))
}

/// Build a request for `erlang:system_flag(Flag, Value)`.
///
/// Returns the previous value of the flag, wrapped in a typed
/// [`SystemFlagPrevious`]. Re-issuing the call with the returned value
/// does not always restore the original setting:
/// [`SystemFlag::TimeOffsetFinalize`] is irreversible,
/// [`SystemFlag::MicrostateAccounting`] reset actions report state
/// rather than a restorable value, [`SystemFlag::MultiScheduling`]
/// blocks are owned by the (transient) calling process so a returned
/// previous state cannot reconstruct them, and
/// [`SystemFlag::SchedulerWallTime`] accounting is tied to the live
/// calling process (see that variant's docs). Out-of-range values for
/// flags capped at `i32::MAX` surface as
/// [`ClusterError::SystemFlagValueOverflow`].
///
/// Reference: `erts/preloaded/src/erlang.erl` `system_flag/2`.
pub fn system_flag(
    rpc: &mut Rpc,
    flag: SystemFlag,
) -> Result<(PendingId, DistMessage, ReplyParser<SystemFlagPrevious>), ClusterError> {
    let env = encode_system_flag_call(&flag).map_err(cluster_error_from_system_info_encode)?;
    let label = env.label;
    let (id, msg) = rpc.call(env.module, env.function, env.args);
    let parser = ReplyParser::new(move |t| {
        parse_system_flag_reply(t, &flag, label)
            .map_err(|e| reply_parse_error_from_system_info(e, label))
    });
    Ok((id, msg, parser))
}

/// Build a request for `erlang:nodes(Filter)`.
///
/// Returns the subset of connected nodes matching `filter`. Delegates to
/// the `system_info` module for both the encoding and the reply decoding.
///
/// Reference: `erts/preloaded/src/erlang.erl` `nodes/1`.
pub fn nodes_filtered(
    rpc: &mut Rpc,
    filter: NodeFilter,
) -> Result<(PendingId, DistMessage, ReplyParser<Vec<NodeName>>), ClusterError> {
    let env = encode_nodes_filtered_call(&filter).map_err(cluster_error_from_system_info_encode)?;
    let label = env.label;
    let (id, msg) = rpc.call(env.module, env.function, env.args);
    let parser = ReplyParser::new(move |t| {
        parse_nodes_reply(t, label).map_err(|e| reply_parse_error_from_system_info(e, label))
    });
    Ok((id, msg, parser))
}

/// Build a request for `erlang:system_info(schedulers_online)`.
///
/// Convenience wrapper around `system_info(SchedulersOnline)` that
/// extracts the `UnsignedInteger` value as `u32`.
pub fn schedulers_online(
    rpc: &mut Rpc,
) -> Result<(PendingId, DistMessage, ReplyParser<u32>), ClusterError> {
    let env = encode_system_info_call(SystemInfoKey::SchedulersOnline);
    let label = env.label;
    let (id, msg) = rpc.call(env.module, env.function, env.args);
    let parser = ReplyParser::new(move |t| {
        let v = parse_system_info_reply(t, SystemInfoKey::SchedulersOnline, label)
            .map_err(|e| reply_parse_error_from_system_info(e, label))?;
        match v {
            SystemInfoValue::UnsignedInteger(n) => {
                u32::try_from(n).map_err(|_| ReplyParseError::UnexpectedShape {
                    context: label,
                    got: TermDescription::Integer,
                })
            }
            _ => Err(ReplyParseError::UnexpectedShape {
                context: label,
                got: describe_system_info_value(&v),
            }),
        }
    });
    Ok((id, msg, parser))
}

/// Build a request for `erlang:node/0`.
///
/// Returns the peer's own node name atom with zero side effects on the
/// peer, which makes it a useful readiness probe: under load, BEAM's
/// `net_kernel` accepts handshakes a beat before the dist control plane
/// is fully stable, so the first RPC on a new connection can return
/// [`crate::cluster::Status::Unknown`]. Calling this first (with a retry loop) is a
/// deterministic readiness check before issuing real work.
/// [`crate::cluster::Session::probe`] is the ergonomics-layer wrapper.
pub fn node(rpc: &mut Rpc) -> Result<(PendingId, DistMessage, ReplyParser<Atom>), ClusterError> {
    let erlang = Atom::known("erlang");
    let node = Atom::known("node");
    let (id, msg) = rpc.call(erlang, node, Term::Nil);
    let parser = ReplyParser::new(parse_node);
    Ok((id, msg, parser))
}

fn parse_node(t: Term) -> Result<Atom, ReplyParseError> {
    if let Some(err) = crate::cluster::parsers::badrpc_error(&t, "erlang:node/0") {
        return Err(err);
    }
    match &t {
        Term::Atom(a) => Ok(a.clone()),
        other => Err(ReplyParseError::UnexpectedShape {
            context: "node reply",
            got: crate::cluster::error::describe_term(other),
        }),
    }
}

/// Build a request for `erlang:nodes/0`.
///
/// Cluster-local: returns the simple `Vec<NodeName>` shape.
pub fn nodes(
    rpc: &mut Rpc,
) -> Result<(PendingId, DistMessage, ReplyParser<Vec<NodeName>>), ClusterError> {
    let erlang = Atom::known("erlang");
    let nodes = Atom::known("nodes");
    let (id, msg) = rpc.call(erlang, nodes, Term::Nil);
    let parser = ReplyParser::new(parse_nodes);
    Ok((id, msg, parser))
}

/// Build a request for `erlang:nodes(connected)`: every connected peer,
/// including hidden nodes.
///
/// `erlang:nodes/0` (no arg) returns visible (published) nodes only; a
/// hidden peer connected via initiator-side dist without `DFLAG_PUBLISHED`
/// is invisible to that call. Partition diagnostics and any caller that
/// asks "who is this peer connected to?" wants the full connection set;
/// `nodes(connected)` is the OTP spelling for that.
///
/// Reference: `erts/preloaded/src/erlang.erl` `nodes/1` (line 11565). This
/// is a BIF (the `erlang.erl` clause is a stub dispatching to C); the
/// connection set is resolved in the runtime, not in `net_kernel`.
pub fn nodes_connected(
    rpc: &mut Rpc,
) -> Result<(PendingId, DistMessage, ReplyParser<Vec<NodeName>>), ClusterError> {
    let erlang = Atom::known("erlang");
    let nodes = Atom::known("nodes");
    let connected = Atom::known("connected");
    let args = Term::List {
        elements: vec![Term::Atom(connected)],
        tail: Box::new(Term::Nil),
    };
    let (id, msg) = rpc.call(erlang, nodes, args);
    let parser = ReplyParser::new(parse_nodes);
    Ok((id, msg, parser))
}

fn parse_nodes(t: Term) -> Result<Vec<NodeName>, ReplyParseError> {
    if let Some(err) = crate::cluster::parsers::badrpc_error(&t, "erlang:nodes/0,1") {
        return Err(err);
    }
    let items = expect_list(&t, "nodes reply")?;
    let mut nodes = Vec::with_capacity(items.len());
    for item in items {
        nodes.push(parse_node_name(item, "nodes reply item")?);
    }
    Ok(nodes)
}

// ---------------------------------------------------------------------------
// Error mapping
// ---------------------------------------------------------------------------

fn cluster_error_from_system_info_encode(err: SystemInfoError) -> ClusterError {
    match err {
        SystemInfoError::FlagValueOverflow { flag, value } => {
            ClusterError::SystemFlagValueOverflow { flag, value }
        }
        SystemInfoError::NestedMultiFilter => ClusterError::NestedNodeFilter,
        SystemInfoError::BadRpc { .. }
        | SystemInfoError::UnexpectedReply { .. }
        | SystemInfoError::DecodeKey { .. } => ClusterError::InvalidArgument {
            reason: "unexpected system-info encode error",
        },
    }
}

/// Describe the ETF shape represented by a decoded system-info value.
///
/// This is useful when a higher-level operation accepts only a subset of
/// [`SystemInfoValue`] variants and needs to retain useful diagnostics after
/// the raw reply term has been decoded.
pub fn describe_system_info_value(value: &SystemInfoValue) -> TermDescription {
    match value {
        SystemInfoValue::String(s) => TermDescription::List {
            length: s.chars().count(),
        },
        SystemInfoValue::Integer(_) | SystemInfoValue::UnsignedInteger(_) => {
            TermDescription::Integer
        }
        SystemInfoValue::Boolean(value) => TermDescription::Atom(value.to_string()),
        SystemInfoValue::EmuFlavor(value) => TermDescription::Atom(
            match value {
                crate::system_info::EmuFlavor::Emu => "emu",
                crate::system_info::EmuFlavor::Jit => "jit",
            }
            .to_owned(),
        ),
        SystemInfoValue::BuildKind(value) => TermDescription::Atom(
            match value {
                crate::system_info::BuildKind::Opt => "opt",
                crate::system_info::BuildKind::Debug => "debug",
                crate::system_info::BuildKind::Gcov => "gcov",
                crate::system_info::BuildKind::Valgrind => "valgrind",
                crate::system_info::BuildKind::Asan => "asan",
                crate::system_info::BuildKind::Gprof => "gprof",
                crate::system_info::BuildKind::Lcnt => "lcnt",
                crate::system_info::BuildKind::Frmptr => "frmptr",
            }
            .to_owned(),
        ),
        SystemInfoValue::OsType(_) => TermDescription::Tuple { arity: 2 },
        SystemInfoValue::OsVersion(_) => TermDescription::Tuple { arity: 3 },
        SystemInfoValue::Endianness(value) => TermDescription::Atom(
            match value {
                crate::system_info::Endianness::Big => "big",
                crate::system_info::Endianness::Little => "little",
            }
            .to_owned(),
        ),
        SystemInfoValue::LogicalProcessors(Some(_))
        | SystemInfoValue::CpuQuota(Some(_))
        | SystemInfoValue::DelayedNodeTableGc(Some(_))
        | SystemInfoValue::HaltFlushTimeout(Some(_)) => TermDescription::Integer,
        SystemInfoValue::LogicalProcessors(None) | SystemInfoValue::CpuQuota(None) => {
            TermDescription::Atom("unknown".to_owned())
        }
        SystemInfoValue::DelayedNodeTableGc(None) | SystemInfoValue::HaltFlushTimeout(None) => {
            TermDescription::Atom("infinity".to_owned())
        }
        SystemInfoValue::TimeOffset(value) => TermDescription::Atom(
            match value {
                crate::system_info::TimeOffset::Preliminary => "preliminary",
                crate::system_info::TimeOffset::Final => "final",
                crate::system_info::TimeOffset::Volatile => "volatile",
            }
            .to_owned(),
        ),
        SystemInfoValue::TimeWarpMode(value) => TermDescription::Atom(
            match value {
                crate::system_info::TimeWarpMode::NoTimeWarp => "no_time_warp",
                crate::system_info::TimeWarpMode::SingleTimeWarp => "single_time_warp",
                crate::system_info::TimeWarpMode::MultiTimeWarp => "multi_time_warp",
            }
            .to_owned(),
        ),
        SystemInfoValue::HeapSizes(values) => TermDescription::List {
            length: values.len(),
        },
        SystemInfoValue::Snifs(values) => TermDescription::List {
            length: values.len(),
        },
        SystemInfoValue::SequentialTracer(_) => TermDescription::Tuple { arity: 2 },
        SystemInfoValue::DynamicTrace(value) => TermDescription::Atom(
            match value {
                crate::system_info::DynamicTrace::None => "none",
                crate::system_info::DynamicTrace::DTrace => "dtrace",
                crate::system_info::DynamicTrace::SystemTap => "systemtap",
                crate::system_info::DynamicTrace::Lttng => "lttng",
            }
            .to_owned(),
        ),
        SystemInfoValue::MultiScheduling(value) => TermDescription::Atom(
            match value {
                crate::system_info::MultiSchedulingStatus::Disabled => "disabled",
                crate::system_info::MultiSchedulingStatus::Blocked => "blocked",
                crate::system_info::MultiSchedulingStatus::BlockedNormal => "blocked_normal",
                crate::system_info::MultiSchedulingStatus::Enabled => "enabled",
            }
            .to_owned(),
        ),
        SystemInfoValue::TolerantTimeofday(enabled) => {
            TermDescription::Atom(if *enabled { "enabled" } else { "disabled" }.to_owned())
        }
        SystemInfoValue::UpdateCpuInfo(changed) => {
            TermDescription::Atom(if *changed { "changed" } else { "unchanged" }.to_owned())
        }
        SystemInfoValue::SystemLogger(value) => match value {
            crate::system_info::SystemLogger::Logger => TermDescription::Atom("logger".to_owned()),
            crate::system_info::SystemLogger::Undefined => {
                TermDescription::Atom("undefined".to_owned())
            }
            crate::system_info::SystemLogger::Pid(_) => TermDescription::Pid,
        },
        SystemInfoValue::OpaqueTerm(term) => crate::cluster::error::describe_term(term),
    }
}

/// Describe the ETF shape represented by a decoded statistics value.
///
/// Higher-level aggregations can use this after decoding when they require a
/// specific [`StatisticsValue`] variant.
pub fn describe_statistics_value(value: &StatisticsValue) -> TermDescription {
    match value {
        StatisticsValue::Integer(_) => TermDescription::Integer,
        StatisticsValue::Pair(_, _) | StatisticsValue::Io { .. } => {
            TermDescription::Tuple { arity: 2 }
        }
        StatisticsValue::GarbageCollection { .. } => TermDescription::Tuple { arity: 3 },
        StatisticsValue::IntegerList(values) => TermDescription::List {
            length: values.len(),
        },
        StatisticsValue::SchedulerWallTime(None) | StatisticsValue::MicrostateAccounting(None) => {
            TermDescription::Atom("undefined".to_owned())
        }
        StatisticsValue::SchedulerWallTime(Some(values)) => TermDescription::List {
            length: values.len(),
        },
        StatisticsValue::MicrostateAccounting(Some(term)) => {
            crate::cluster::error::describe_term(term)
        }
    }
}

/// Map the `system_info` module's sans-io codec error onto cluster's
/// `ReplyParseError`. Mirrors the shape used by `cluster::app` and
/// `cluster::process`.
fn reply_parse_error_from_system_info(
    err: SystemInfoError,
    fallback_label: &'static str,
) -> ReplyParseError {
    use crate::cluster::error::TermDescription as Cluster;
    use crate::system_info::TermDescription as SrcTd;

    fn map_td(td: SrcTd) -> Cluster {
        match td {
            SrcTd::Atom(s) => Cluster::Atom(s),
            SrcTd::Integer(_) => Cluster::Integer,
            SrcTd::Tuple(n) => Cluster::Tuple { arity: n },
            SrcTd::List { length } => Cluster::List { length },
            SrcTd::Pid => Cluster::Pid,
            SrcTd::Port => Cluster::Port,
            SrcTd::Map { entries } => Cluster::Map { entries },
            SrcTd::NativeRecord { fields } => Cluster::NativeRecord { fields },
            SrcTd::Binary { bytes } => Cluster::Binary { bytes },
            SrcTd::BitBinary { .. } => Cluster::BitBinary,
            SrcTd::OtherShape => Cluster::Other,
        }
    }

    match err {
        SystemInfoError::BadRpc { call, reason } => ReplyParseError::BadRpc {
            context: call,
            reason: crate::cluster::error::describe_term(&reason),
        },
        SystemInfoError::UnexpectedReply { call, term } => ReplyParseError::UnexpectedShape {
            context: call,
            got: crate::cluster::error::describe_term(&term),
        },
        SystemInfoError::DecodeKey { call, key: _, got } => ReplyParseError::UnexpectedShape {
            context: call,
            got: map_td(got),
        },
        SystemInfoError::FlagValueOverflow { flag, value } => unreachable!(
            "{fallback_label}: FlagValueOverflow is an encode-side error (flag={flag}, value={value}); reply-parse paths cannot surface it"
        ),
        SystemInfoError::NestedMultiFilter => unreachable!(
            "{fallback_label}: NestedMultiFilter is an encode-side error; reply-parse paths cannot surface it"
        ),
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------
