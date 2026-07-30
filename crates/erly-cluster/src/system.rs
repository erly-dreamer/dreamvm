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
//! `nodes(Filter)` delegate to `erly-system-info` so the wire shape
//! lives in one place. `nodes/0` and `nodes(connected)` stay
//! cluster-local.
//!
//! Reference: `erts/preloaded/src/erlang.erl`.

use erly_etf::Term;
use erly_rpc::{PendingId, Rpc};
use erly_symbols::{Atom, NodeName};
use erly_system_info::{
    SystemInfoError, encode_memory_call, encode_nodes_filtered_call, encode_statistics_call,
    encode_system_flag_call, encode_system_info_call, parse_memory_reply, parse_nodes_reply,
    parse_statistics_reply, parse_system_flag_reply, parse_system_info_reply,
};

use crate::{
    ReplyParser,
    error::{ClusterError, ReplyParseError, TermDescription},
    parsers::{expect_list, parse_node_name},
};

use erly_erldist::DistMessage;

// ---------------------------------------------------------------------------
// Types re-exported from erly-system-info (per ADR 0017)
// ---------------------------------------------------------------------------

/// The closed `SystemInfoKey` enum, the OTP system-info key set owned by
/// `erly-system-info`.
pub use erly_system_info::SystemInfoKey;

/// Typed value union per `SystemInfoKey`.
///
/// Carries variants for typed enumerations (`EmuFlavor`, `BuildKind`,
/// `TimeOffset`, `TimeWarpMode`), booleans, signed integers
/// (`Integer(i64)`, for `Creation` and `StartTime` keys that carry
/// signed values), unsigned integers (`UnsignedInteger(u64)`), the
/// `LogicalProcessors(Option<u32>)` shape, and heap-size lists.
pub use erly_system_info::SystemInfoValue;

/// Assembled `SystemInfo` struct keyed by `SystemInfoKey`.
pub use erly_system_info::SystemInfo;

pub use erly_system_info::{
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
/// [`SystemFlagPrevious`] so callers can restore the original setting if
/// needed. Out-of-range values for flags capped at `i32::MAX`
/// surface as [`ClusterError::SystemFlagValueOverflow`].
///
/// Reference: `erts/preloaded/src/erlang.erl` `system_flag/2`.
pub fn system_flag(
    rpc: &mut Rpc,
    flag: SystemFlag,
) -> Result<(PendingId, DistMessage, ReplyParser<SystemFlagPrevious>), ClusterError> {
    let env = encode_system_flag_call(&flag).map_err(cluster_error_from_system_info_encode)?;
    let label = env.label;
    let (id, msg) = rpc.call(env.module, env.function, env.args);
    let flag_clone = flag.clone();
    let parser = ReplyParser::new(move |t| {
        parse_system_flag_reply(t, &flag_clone, label)
            .map_err(|e| reply_parse_error_from_system_info(e, label))
    });
    Ok((id, msg, parser))
}

/// Build a request for `erlang:nodes(Filter)`.
///
/// Returns the subset of connected nodes matching `filter`. Delegates to
/// `erly-system-info` for both the encoding and the reply decoding.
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
/// [`crate::Status::Unknown`]. Calling this first (with a retry loop) is a
/// deterministic readiness check before issuing real work.
/// [`crate::Session::probe`] is the ergonomics-layer wrapper.
pub fn node(rpc: &mut Rpc) -> Result<(PendingId, DistMessage, ReplyParser<Atom>), ClusterError> {
    let erlang = Atom::known("erlang");
    let node = Atom::known("node");
    let (id, msg) = rpc.call(erlang, node, Term::Nil);
    let parser = ReplyParser::new(parse_node);
    Ok((id, msg, parser))
}

fn parse_node(t: Term) -> Result<Atom, ReplyParseError> {
    if let Some(err) = crate::parsers::badrpc_error(&t, "erlang:node/0") {
        return Err(err);
    }
    match &t {
        Term::Atom(a) => Ok(a.clone()),
        other => Err(ReplyParseError::UnexpectedShape {
            context: "node reply",
            got: crate::error::describe_term(other),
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
    if let Some(err) = crate::parsers::badrpc_error(&t, "erlang:nodes/0,1") {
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

fn describe_system_info_value(value: &SystemInfoValue) -> TermDescription {
    match value {
        SystemInfoValue::String(s) => TermDescription::List { length: s.len() },
        SystemInfoValue::Integer(_) | SystemInfoValue::UnsignedInteger(_) => {
            TermDescription::Integer
        }
        SystemInfoValue::Boolean(_) => TermDescription::Atom("boolean".to_owned()),
        SystemInfoValue::EmuFlavor(_)
        | SystemInfoValue::BuildKind(_)
        | SystemInfoValue::Endianness(_)
        | SystemInfoValue::DynamicTrace(_)
        | SystemInfoValue::MultiScheduling(_)
        | SystemInfoValue::TimeOffset(_)
        | SystemInfoValue::TimeWarpMode(_)
        | SystemInfoValue::TolerantTimeofday(_)
        | SystemInfoValue::UpdateCpuInfo(_) => TermDescription::Atom("typed atom".to_owned()),
        SystemInfoValue::LogicalProcessors(Some(_))
        | SystemInfoValue::CpuQuota(Some(_))
        | SystemInfoValue::DelayedNodeTableGc(Some(_))
        | SystemInfoValue::HaltFlushTimeout(Some(_)) => TermDescription::Integer,
        SystemInfoValue::LogicalProcessors(None)
        | SystemInfoValue::CpuQuota(None)
        | SystemInfoValue::DelayedNodeTableGc(None)
        | SystemInfoValue::HaltFlushTimeout(None) => TermDescription::Atom("sentinel".to_owned()),
        SystemInfoValue::HeapSizes(values) => TermDescription::List {
            length: values.len(),
        },
        SystemInfoValue::Snifs(values) => TermDescription::List {
            length: values.len(),
        },
        SystemInfoValue::OsType(_)
        | SystemInfoValue::OsVersion(_)
        | SystemInfoValue::SequentialTracer(_)
        | SystemInfoValue::SystemLogger(_)
        | SystemInfoValue::OpaqueTerm(_) => TermDescription::Other,
    }
}

/// Map `erly-system-info`'s sans-io codec error onto cluster's
/// `ReplyParseError`. Mirrors the shape used by `cluster::app` and
/// `cluster::process`.
fn reply_parse_error_from_system_info(
    err: SystemInfoError,
    fallback_label: &'static str,
) -> ReplyParseError {
    use crate::error::TermDescription as Cluster;
    use erly_system_info::TermDescription as SrcTd;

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
            SrcTd::OtherShape => Cluster::Other,
        }
    }

    match err {
        SystemInfoError::BadRpc { call, reason } => ReplyParseError::BadRpc {
            context: call,
            reason: crate::error::describe_term(&reason),
        },
        SystemInfoError::UnexpectedReply { call, term } => ReplyParseError::UnexpectedShape {
            context: call,
            got: crate::error::describe_term(&term),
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
