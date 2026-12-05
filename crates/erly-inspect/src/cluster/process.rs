//! `process` submodule: per-process introspection verbs.
//!
//! Wraps the OTP introspection BIFs:
//! - `erlang:processes/0` (list all pids)
//! - `erlang:process_info/2` (keyed info for one process)
//! - `erlang:registered/0` (registered names)
//! - `erlang:whereis/1` (name to pid or port)
//! - `erlang:is_process_alive/1` (liveness check)
//!
//! Reference: `erts/preloaded/src/erlang.erl`.
//!
//! Every public function returns a `(PendingId, DistMessage, ReplyParser<T>)`
//! triple per the crate-wide sans-io contract.
//!
//! `info` delegates to the `process_info` module's public encoders and
//! decoders so the wire shape lives in one place. The other four verbs
//! stay cluster-local because they are not in that module's scope.
//!
//! # `ProcessInfoKeys` naming
//!
//! `ProcessInfoKeys::DEFAULT` (constant) and
//! `ProcessInfoKeys::default_set()` (constructor) name a curated
//! 23-key subset covering the keys most introspection tools want.
//! `ProcessInfoKeys::all()` returns every unit variant of
//! `erly_inspect::process_info::Item` (40 keys); the parameterized
//! `DictionaryKey(Term)` is excluded because it requires a
//! per-call key argument. Callers wanting dictionary-key queries
//! mix them into a custom `Vec<Item>`.

use crate::deps::erly_rpc::{PendingId, Rpc};
use crate::process_info::{
    ProcessInfoError, QueryForm, encode_process_info_items_call, parse_process_info_reply,
};
use erly_etf::Term;
use erly_symbols::{Atom, Pid, Port};

use crate::cluster::{
    ReplyParser,
    error::{ClusterError, ReplyParseError},
    parsers::{badrpc_error, expect_atom, expect_bool, expect_list, expect_pid},
};

use crate::deps::erly_erldist::DistMessage;

// ---------------------------------------------------------------------------
// Types re-exported from `crate::process_info` (per ADR 0017)
// ---------------------------------------------------------------------------

/// The closed `Item` enum mirroring OTP's `pi_args[]` table (41 variants).
///
/// The parameterized `DictionaryKey(Term)` variant corresponds to the
/// `{dictionary, Key}` per-key process-dictionary query form.
pub use crate::process_info::Item;

/// Typed reply struct for `process_info/2`.
///
/// Carries `links: Option<Vec<LinkTarget>>` (linked ports are
/// represented, matching the OTP `process_info(_, links)` spec),
/// `monitors: Option<Vec<MonitorTarget>>` (a richer enum including
/// port and name-on-node forms), and several additional optional
/// fields.
pub use crate::process_info::ProcessInfo;

pub use crate::process_info::{
    BinaryRef, DictionaryEntry, GarbageCollection, LastCall, LastCalls, LinkTarget, MaxHeapSize,
    MessageQueueData, Mfa, MfaLocation, MonitorBy, MonitorTarget, ProcessPriority, ProcessStatus,
    StackFrame, StackFrameArity, Suspending,
};

// ---------------------------------------------------------------------------
// ProcessInfoKeys -- cluster-local ergonomics wrapper
// ---------------------------------------------------------------------------

/// A typed request set for `erlang:process_info/2`.
///
/// Thin wrapper over `Vec<Item>` carrying two stable named sets:
/// [`ProcessInfoKeys::DEFAULT`] (a curated 23-key subset covering the
/// keys most introspection tools want) and the every-unit-variant set
/// returned by [`ProcessInfoKeys::all`] (every unit variant of `Item`;
/// the parameterized `DictionaryKey(Term)` is excluded).
///
/// Construct with [`ProcessInfoKeys::default_set`],
/// [`ProcessInfoKeys::all`], or wrap an existing `Vec<Item>`
/// directly.
///
/// Request order matters on the wire: OTP returns reply entries in the
/// same order as the keys passed in, and the decoder pairs entries with
/// requests positionally. Duplicates are not deduplicated by this
/// wrapper; the inner `Vec` is the source of truth. The decoded
/// [`ProcessInfo`] projects the entries into named fields (plus the
/// `dictionary_keys` vector), so consumers read values by field, not by
/// position.
#[derive(Debug, Clone)]
pub struct ProcessInfoKeys(pub Vec<Item>);

impl ProcessInfoKeys {
    /// The curated default subset, in a stable order.
    ///
    /// A 23-key set covering the `process_info` keys most useful for
    /// general introspection. It includes the full `messages` queue and
    /// the whole process `dictionary`, which can be expensive on a busy
    /// process: a large mailbox or dictionary is copied into the reply in
    /// full. Callers that want the full unit-variant surface use
    /// [`ProcessInfoKeys::all`]; callers that want a different mix (for
    /// example without `Messages` or `Dictionary`) construct a custom
    /// `ProcessInfoKeys` from a `Vec<Item>` directly.
    pub const DEFAULT: &'static [Item] = &[
        Item::CurrentFunction,
        Item::CurrentLocation,
        Item::CurrentStacktrace,
        Item::Status,
        Item::Priority,
        Item::TrapExit,
        Item::MessageQueueLen,
        Item::Messages,
        Item::Dictionary,
        Item::Links,
        Item::MonitoredBy,
        Item::Monitors,
        Item::RegisteredName,
        Item::GroupLeader,
        Item::TotalHeapSize,
        Item::HeapSize,
        Item::StackSize,
        Item::Memory,
        Item::GarbageCollection,
        Item::Reductions,
        Item::LastCalls,
        Item::Trace,
        Item::ErrorHandler,
    ];

    /// Build a `ProcessInfoKeys` from the curated default subset.
    pub fn default_set() -> Self {
        Self(Self::DEFAULT.to_vec())
    }

    /// Build a `ProcessInfoKeys` containing every unit variant of
    /// [`Item`] (40 keys).
    ///
    /// The parameterized [`Item::DictionaryKey`] is excluded because
    /// it requires a per-call `Term` argument. Callers wanting
    /// dictionary-key queries mix them into a custom `Vec<Item>`.
    ///
    /// Delegates to [`crate::process_info::Item::all_unit_variants`],
    /// which is the authoritative source. Adding a new variant to
    /// `Item` flows through here automatically.
    pub fn all() -> Self {
        Self(Item::all_unit_variants().to_vec())
    }
}

// ---------------------------------------------------------------------------
// RegisteredEntry: cluster-local (not in process_info scope)
// ---------------------------------------------------------------------------

/// A registered name entry from `erlang:registered/0`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredEntry {
    /// The registered name.
    pub name: Atom,
}

// ---------------------------------------------------------------------------
// WhereisTarget -- cluster-local
// ---------------------------------------------------------------------------

/// Target of a `erlang:whereis/1` resolution.
///
/// OTP's `erlang:whereis/1` returns `pid() | port() | undefined`
/// (`erts/preloaded/src/erlang.erl` `whereis/1` spec). A name registered
/// via `register/2` against a port (for example a `gen_tcp:listen`
/// socket registered for service discovery, or a custom driver
/// registered under a symbolic name) resolves to a `port()`, not a
/// `pid()`.
///
/// The `whereis` reply only ever carries a pid or a port, so a narrow
/// enum here matches the wire shape exactly. The wider `LinkTarget`
/// from the `process_info` module covers `Pid | Port | Atom` for
/// `process_info(_, links)` and is a separate domain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WhereisTarget {
    /// The name resolved to a process pid.
    Pid(Pid),
    /// The name resolved to a port.
    Port(Port),
}

// ---------------------------------------------------------------------------
// Public verb functions
// ---------------------------------------------------------------------------

/// Build a request for `erlang:processes/0`.
///
/// Reply is a list of pids of all processes on the node.
pub fn list(
    rpc: &mut Rpc,
) -> Result<(PendingId, DistMessage, ReplyParser<Vec<Pid>>), ClusterError> {
    let erlang = Atom::known("erlang");
    let processes = Atom::known("processes");
    let (id, msg) = rpc.call(erlang, processes, Term::Nil);
    let parser = ReplyParser::new(parse_pid_list);
    Ok((id, msg, parser))
}

fn parse_pid_list(t: Term) -> Result<Vec<Pid>, ReplyParseError> {
    if let Some(err) = badrpc_error(&t, "erlang:processes/0") {
        return Err(err);
    }
    let items = expect_list(&t, "processes reply")?;
    let mut pids = Vec::with_capacity(items.len());
    for item in items {
        pids.push(expect_pid(item, "processes reply item")?);
    }
    Ok(pids)
}

/// Build a request for `erlang:process_info/2` with a list of keys.
///
/// Reply is decoded by `process_info::parse_process_info_reply`
/// and returns either `Ok(Some(ProcessInfo))` (process alive) or
/// `Ok(None)` (process has exited). The wire shape and reply types are
/// owned by the `process_info` module; this verb is a thin shim that wraps
/// the codec into cluster's sans-io triple.
pub fn info(
    rpc: &mut Rpc,
    pid: Pid,
    keys: ProcessInfoKeys,
) -> Result<(PendingId, DistMessage, ReplyParser<Option<ProcessInfo>>), ClusterError> {
    let env = encode_process_info_items_call(pid, &keys.0);
    let label = env.label;
    let (id, msg) = rpc.call(env.module, env.function, env.args);
    let requested = keys.0;
    let parser = ReplyParser::new(move |t| {
        parse_process_info_reply(t, label, QueryForm::ItemList, &requested)
            .map_err(reply_parse_error_from_process_info)
    });
    Ok((id, msg, parser))
}

/// Build a request for `erlang:registered/0`.
pub fn registered(
    rpc: &mut Rpc,
) -> Result<(PendingId, DistMessage, ReplyParser<Vec<RegisteredEntry>>), ClusterError> {
    let erlang = Atom::known("erlang");
    let registered = Atom::known("registered");
    let (id, msg) = rpc.call(erlang, registered, Term::Nil);
    let parser = ReplyParser::new(parse_registered);
    Ok((id, msg, parser))
}

fn parse_registered(t: Term) -> Result<Vec<RegisteredEntry>, ReplyParseError> {
    if let Some(err) = badrpc_error(&t, "erlang:registered/0") {
        return Err(err);
    }
    let items = expect_list(&t, "registered reply")?;
    let mut entries = Vec::with_capacity(items.len());
    for item in items {
        let name = expect_atom(item, "registered name")?;
        entries.push(RegisteredEntry { name });
    }
    Ok(entries)
}

/// Build a request for `erlang:whereis/1`.
///
/// Reply is a `pid()`, a `port()`, or the atom `undefined`
/// (`erts/preloaded/src/erlang.erl` whereis/1 spec). The parser surfaces
/// pid/port as the matching [`WhereisTarget`] variant; `undefined`
/// becomes `None`.
pub fn whereis(
    rpc: &mut Rpc,
    name: Atom,
) -> Result<(PendingId, DistMessage, ReplyParser<Option<WhereisTarget>>), ClusterError> {
    let erlang = Atom::known("erlang");
    let whereis = Atom::known("whereis");
    let args = Term::List {
        elements: vec![Term::Atom(name)],
        tail: Box::new(Term::Nil),
    };
    let (id, msg) = rpc.call(erlang, whereis, args);
    let parser = ReplyParser::new(parse_whereis);
    Ok((id, msg, parser))
}

fn parse_whereis(t: Term) -> Result<Option<WhereisTarget>, ReplyParseError> {
    if let Some(err) = badrpc_error(&t, "erlang:whereis/1") {
        return Err(err);
    }
    match &t {
        Term::Atom(a) if a.as_str() == "undefined" => Ok(None),
        Term::Pid(p) => Ok(Some(WhereisTarget::Pid(p.clone()))),
        Term::Port(p) => Ok(Some(WhereisTarget::Port(p.clone()))),
        other => Err(ReplyParseError::UnexpectedShape {
            context: "whereis reply",
            got: crate::cluster::error::describe_term(other),
        }),
    }
}

/// Build a request for `erlang:is_process_alive/1`.
///
/// The call executes on the peer, so `pid` must identify a process on the
/// peer node (the BIF's documented contract: "`Pid` must refer to a process
/// at the local node", `erts/preloaded/src/erlang.erl`). A pid belonging to
/// any other node makes the remote call fail: OTP surfaces the
/// `{badrpc, {'EXIT', {badarg, _}}}` envelope, which this parser maps to
/// [`ReplyParseError::BadRpc`], and a pid from a previous incarnation of
/// the peer reports `false`. Neither outcome describes a process on the
/// caller's own node.
pub fn is_alive(
    rpc: &mut Rpc,
    pid: Pid,
) -> Result<(PendingId, DistMessage, ReplyParser<bool>), ClusterError> {
    let erlang = Atom::known("erlang");
    let is_process_alive = Atom::known("is_process_alive");
    let args = Term::List {
        elements: vec![Term::Pid(pid)],
        tail: Box::new(Term::Nil),
    };
    let (id, msg) = rpc.call(erlang, is_process_alive, args);
    let parser = ReplyParser::new(|t| {
        if let Some(err) = badrpc_error(&t, "erlang:is_process_alive/1") {
            return Err(err);
        }
        expect_bool(&t, "is_process_alive reply")
    });
    Ok((id, msg, parser))
}

// ---------------------------------------------------------------------------
// Error mapping
// ---------------------------------------------------------------------------

/// Map the `process_info` module's sans-io codec error onto cluster's
/// `ReplyParseError`. Mirrors the shape used by `cluster::app`.
fn reply_parse_error_from_process_info(err: ProcessInfoError) -> ReplyParseError {
    use crate::cluster::error::TermDescription as Cluster;
    use crate::process_info::TermDescription as SrcTd;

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
        ProcessInfoError::BadRpc { call, reason } => ReplyParseError::BadRpc {
            context: call,
            reason: crate::cluster::error::describe_term(&reason),
        },
        ProcessInfoError::UnexpectedReply { call, term } => ReplyParseError::UnexpectedShape {
            context: call,
            got: crate::cluster::error::describe_term(&term),
        },
        ProcessInfoError::DecodeItem { call, item: _, got } => ReplyParseError::UnexpectedShape {
            context: call,
            got: map_td(got),
        },
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------
