//! ETF encoding for system-info BIF RPC envelopes.
//!
//! One entry point per public `SystemInfoLive` method:
//!
//! - `encode_system_info_call` -- `erlang:system_info(Key)`
//! - `encode_statistics_call` -- `erlang:statistics(Key)`
//! - `encode_memory_call` -- `erlang:memory()`
//! - `encode_memory_one_call` -- `erlang:memory(Type)`
//! - `encode_nodes_call` -- `erlang:nodes()`
//! - `encode_nodes_filtered_call` -- `erlang:nodes(Filter)` or `erlang:nodes([Filters])`
//! - `encode_nodes_with_info_call` -- `erlang:nodes(Filters, Options)` -- nodes/2
//! - `encode_system_flag_call` -- `erlang:system_flag(Flag, Value)`

use rizer_etf::Term;

use crate::error::SystemInfoError;
use crate::keys::{
    MemoryType, NodeFilter, NodesInfoOptions, StatisticsKey, SystemFlag, SystemInfoKey, known_atom,
};

pub use rizer_rpc::RpcEnvelope;

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Encode an `erlang:system_info(Key)` envelope.
///
/// Single-key-per-call design: the BIF does not accept a list of keys.
/// `system_info_many` loops this on the local side -- N keys = N round trips.
///
/// Reference: `erts/preloaded/src/erlang.erl::system_info/1`, lines 10409-10510.
pub fn encode_system_info_call(key: SystemInfoKey) -> RpcEnvelope {
    RpcEnvelope {
        module: known_atom("erlang"),
        function: known_atom("system_info"),
        args: list1(Term::Atom(known_atom(key.atom_name()))),
        label: "erlang:system_info",
    }
}

/// Encode an `erlang:statistics(Key)` envelope.
///
/// Reference: `erts/preloaded/src/erlang.erl::statistics/1`, lines 9372-9432.
pub fn encode_statistics_call(key: StatisticsKey) -> RpcEnvelope {
    RpcEnvelope {
        module: known_atom("erlang"),
        function: known_atom("statistics"),
        args: list1(Term::Atom(known_atom(key.atom_name()))),
        label: "erlang:statistics",
    }
}

/// Encode an `erlang:memory()` envelope.
///
/// Returns a proplist of all memory categories.
///
/// Reference: `erts/preloaded/src/erlang.erl::memory/0`, lines 13018-13035.
pub fn encode_memory_call() -> RpcEnvelope {
    RpcEnvelope {
        module: known_atom("erlang"),
        function: known_atom("memory"),
        args: Term::Nil,
        label: "erlang:memory",
    }
}

/// Encode an `erlang:memory(Type)` envelope.
///
/// Returns a single `u64` for one memory category.
///
/// Reference: `erts/preloaded/src/erlang.erl::memory/1`, lines 13062-13099.
pub fn encode_memory_one_call(ty: MemoryType) -> RpcEnvelope {
    RpcEnvelope {
        module: known_atom("erlang"),
        function: known_atom("memory"),
        args: list1(Term::Atom(known_atom(ty.atom_name()))),
        label: "erlang:memory",
    }
}

/// Encode an `erlang:nodes()` envelope.
///
/// Returns the list of visible (published) connected nodes.
///
/// Reference: `erts/preloaded/src/erlang.erl::nodes/0`, lines 11530-11639.
pub fn encode_nodes_call() -> RpcEnvelope {
    RpcEnvelope {
        module: known_atom("erlang"),
        function: known_atom("nodes"),
        args: Term::Nil,
        label: "erlang:nodes",
    }
}

/// Encode an `erlang:nodes(Filter)` envelope.
///
/// For a `Multi(filters)` variant, builds `erlang:nodes([f1, f2, ...])`.
/// For single-atom filters, builds `erlang:nodes(atom)`.
///
/// Returns `Err(SystemInfoError::NestedMultiFilter)` if `filter` is a
/// `Multi` that contains another `Multi` -- nested lists are not valid OTP
/// argument shapes for `nodes/1,2`, and `NodeFilter` is user-constructible.
///
/// Reference: `erts/preloaded/src/erlang.erl::nodes/1`, lines 11530-11639.
pub fn encode_nodes_filtered_call(filter: &NodeFilter) -> Result<RpcEnvelope, SystemInfoError> {
    let arg = node_filter_to_term(filter)?;
    Ok(RpcEnvelope {
        module: known_atom("erlang"),
        function: known_atom("nodes"),
        args: list1(arg),
        label: "erlang:nodes",
    })
}

/// Encode an `erlang:nodes(Filters, Options)` envelope.
///
/// Per the spec at `erts/preloaded/src/erlang.erl:11630`, `InfoOpts` is
/// an Erlang map `#{connection_id => boolean(), node_type => boolean()}`,
/// not a proplist. Encoding as a proplist surfaces as `badarg` on the
/// remote and would be unreachable through the public API.
///
/// An empty options request is encoded as `#{}` (an empty map), not
/// `[]` -- the BIF accepts both per spec but the map form is canonical.
///
/// Returns `Err(SystemInfoError::NestedMultiFilter)` if `filter` is a
/// `Multi` that contains another `Multi` -- see `encode_nodes_filtered_call`.
///
/// Reference: `erts/preloaded/src/erlang.erl::nodes/2`, lines 11530-11639.
pub fn encode_nodes_with_info_call(
    filter: &NodeFilter,
    opts: &NodesInfoOptions,
) -> Result<RpcEnvelope, SystemInfoError> {
    let filter_term = node_filter_to_term(filter)?;
    let mut pairs: Vec<(Term, Term)> = Vec::new();
    if opts.connection_id {
        pairs.push((
            Term::Atom(known_atom("connection_id")),
            Term::Atom(known_atom("true")),
        ));
    }
    if opts.node_type {
        pairs.push((
            Term::Atom(known_atom("node_type")),
            Term::Atom(known_atom("true")),
        ));
    }
    let opts_term = Term::Map(pairs);
    Ok(RpcEnvelope {
        module: known_atom("erlang"),
        function: known_atom("nodes"),
        args: Term::List {
            elements: vec![filter_term, opts_term],
            tail: Box::new(Term::Nil),
        },
        label: "erlang:nodes",
    })
}

/// Encode an `erlang:system_flag(Flag, Value)` envelope.
///
/// The reply is the previous value of the flag (not `{ok, PrevValue}`).
///
/// Returns `Err(SystemInfoError::FlagValueOverflow)` if a `u32` flag value
/// exceeds `i32::MAX` and cannot be encoded without silent truncation.
/// OTP's `system_flag/2` BIF accepts small integers for all `u32`-typed
/// variants; values above `i32::MAX` would wrap to a negative integer on the
/// wire and result in `badarg` or wrong behaviour at the remote end.
///
/// Reference: `erts/preloaded/src/erlang.erl::system_flag/2`, lines 9912-9975.
pub fn encode_system_flag_call(flag: &SystemFlag) -> Result<RpcEnvelope, SystemInfoError> {
    let flag_atom = Term::Atom(known_atom(flag.flag_name()));
    let value_term = system_flag_value_to_term(flag)?;
    Ok(RpcEnvelope {
        module: known_atom("erlang"),
        function: known_atom("system_flag"),
        args: Term::List {
            elements: vec![flag_atom, value_term],
            tail: Box::new(Term::Nil),
        },
        label: "erlang:system_flag",
    })
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Build a one-element proper list.
fn list1(elem: Term) -> Term {
    Term::List {
        elements: vec![elem],
        tail: Box::new(Term::Nil),
    }
}

/// Convert a `NodeFilter` to its wire term.
///
/// Single-atom filters -> `Term::Atom`. `Multi(filters)` -> a proper list
/// of atoms (the `nodes/1,2` list-of-types form).
///
/// Returns `Err(SystemInfoError::NestedMultiFilter)` if any element of a
/// `Multi` is itself a `Multi`. OTP accepts only flat atom lists.
fn node_filter_to_term(filter: &NodeFilter) -> Result<Term, SystemInfoError> {
    match filter {
        NodeFilter::Multi(filters) => {
            let mut atoms: Vec<Term> = Vec::with_capacity(filters.len());
            for f in filters {
                match f.atom_name() {
                    Some(name) => atoms.push(Term::Atom(known_atom(name))),
                    None => return Err(SystemInfoError::NestedMultiFilter),
                }
            }
            if atoms.is_empty() {
                Ok(Term::Nil)
            } else {
                Ok(Term::List {
                    elements: atoms,
                    tail: Box::new(Term::Nil),
                })
            }
        }
        other => Ok(Term::Atom(known_atom(
            other
                .atom_name()
                .expect("non-Multi filter must have atom_name"),
        ))),
    }
}

/// Convert the value portion of a `SystemFlag` to its wire term.
///
/// u32 values are encoded as `Term::Integer(i32)`. Values above `i32::MAX`
/// are rejected with `FlagValueOverflow` -- a silent `as i32` cast would
/// produce a negative integer on the wire, which OTP would reject as `badarg`
/// or silently misinterpret.
fn system_flag_value_to_term(flag: &SystemFlag) -> Result<Term, SystemInfoError> {
    let term = match flag {
        SystemFlag::BacktraceDepth(n) => Term::Integer(u32_to_flag_i32(*n, flag.flag_name())?),
        SystemFlag::FullsweepAfter(n) => Term::Integer(u32_to_flag_i32(*n, flag.flag_name())?),
        SystemFlag::SchedulerWallTime(b) => {
            Term::Atom(known_atom(if *b { "true" } else { "false" }))
        }
        SystemFlag::MicrostateAccounting(a) => Term::Atom(known_atom(a.atom_name())),
        SystemFlag::SchedulersOnline(n) => Term::Integer(u32_to_flag_i32(*n, flag.flag_name())?),
        SystemFlag::DirtyCpuSchedulersOnline(n) => {
            Term::Integer(u32_to_flag_i32(*n, flag.flag_name())?)
        }
        SystemFlag::MultiScheduling(s) => Term::Atom(known_atom(s.atom_name())),
        SystemFlag::OutstandingSystemRequestsLimit(n) => {
            Term::Integer(u32_to_flag_i32(*n, flag.flag_name())?)
        }
    };
    Ok(term)
}

/// Guard a u32 flag value against overflow into i32.
///
/// OTP's `system_flag/2` accepts small integers; values above `i32::MAX`
/// would wrap silently to negative on the wire and produce `badarg` or
/// wrong behaviour at the remote end.
fn u32_to_flag_i32(n: u32, flag: &'static str) -> Result<i32, SystemInfoError> {
    i32::try_from(n).map_err(|_| SystemInfoError::FlagValueOverflow { flag, value: n })
}
