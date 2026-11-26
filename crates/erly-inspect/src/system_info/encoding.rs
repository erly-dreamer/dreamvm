//! ETF encoding for system-info BIF RPC envelopes.
//!
//! One entry point per public `SystemInfoClient` method:
//!
//! - `encode_system_info_call` -- `erlang:system_info(Key)`
//! - `encode_statistics_call` -- `erlang:statistics(Key)`
//! - `encode_memory_call` -- `erlang:memory()`
//! - `encode_memory_one_call` -- `erlang:memory(Type)`
//! - `encode_nodes_call` -- `erlang:nodes()`
//! - `encode_nodes_filtered_call` -- `erlang:nodes(Filter)` or `erlang:nodes([Filters])`
//! - `encode_nodes_with_info_call` -- `erlang:nodes(Filters, Options)` -- nodes/2
//! - `encode_system_flag_call` -- `erlang:system_flag(Flag, Value)`

use erly_etf::{BigInt, Sign, Term};
use erly_symbols::Atom;

use crate::system_info::error::SystemInfoError;
use crate::system_info::keys::{
    MaxHeapSize, MaxHeapSizeOptions, MemoryType, NodeFilter, NodesInfoOptions, StatisticsKey,
    SystemFlag, SystemInfoKey,
};

pub use crate::deps::erly_rpc::RpcEnvelope;

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Encode an `erlang:system_info(Key)` envelope.
///
/// The BIF takes a single key per call (not a list), so querying N keys
/// is N round trips. The blocking client's `system_info_many` helper
/// drives that loop.
///
/// Reference: `erts/preloaded/src/erlang.erl::system_info/1`, lines 10409-10510.
pub fn encode_system_info_call(key: SystemInfoKey) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("erlang"),
        function: Atom::known("system_info"),
        args: list1(key.key_term()),
        label: "erlang:system_info",
    }
}

/// Encode an `erlang:statistics(Key)` envelope.
///
/// Reference: `erts/preloaded/src/erlang.erl::statistics/1`, lines 9372-9432.
pub fn encode_statistics_call(key: StatisticsKey) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("erlang"),
        function: Atom::known("statistics"),
        args: list1(Term::Atom(Atom::known(key.atom_name()))),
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
        module: Atom::known("erlang"),
        function: Atom::known("memory"),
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
        module: Atom::known("erlang"),
        function: Atom::known("memory"),
        args: list1(Term::Atom(Atom::known(ty.atom_name()))),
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
        module: Atom::known("erlang"),
        function: Atom::known("nodes"),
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
/// `Multi` that contains another `Multi`: nested lists are not valid OTP
/// argument shapes for `nodes/1,2`, and `NodeFilter` is user-constructible.
///
/// Reference: `erts/preloaded/src/erlang.erl::nodes/1`, lines 11530-11639.
pub fn encode_nodes_filtered_call(filter: &NodeFilter) -> Result<RpcEnvelope, SystemInfoError> {
    let arg = node_filter_to_term(filter)?;
    Ok(RpcEnvelope {
        module: Atom::known("erlang"),
        function: Atom::known("nodes"),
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
/// `[]`: the BIF accepts both per spec but the map form is canonical.
///
/// Returns `Err(SystemInfoError::NestedMultiFilter)` if `filter` is a
/// `Multi` that contains another `Multi`; see `encode_nodes_filtered_call`.
///
/// Reference: `erts/preloaded/src/erlang.erl::nodes/2`, lines 11625-11639.
pub fn encode_nodes_with_info_call(
    filter: &NodeFilter,
    opts: &NodesInfoOptions,
) -> Result<RpcEnvelope, SystemInfoError> {
    let filter_term = node_filter_to_term(filter)?;
    let mut pairs: Vec<(Term, Term)> = Vec::new();
    if opts.connection_id {
        pairs.push((
            Term::Atom(Atom::known("connection_id")),
            Term::Atom(Atom::known("true")),
        ));
    }
    if opts.node_type {
        pairs.push((
            Term::Atom(Atom::known("node_type")),
            Term::Atom(Atom::known("true")),
        ));
    }
    let opts_term = Term::Map(pairs);
    Ok(RpcEnvelope {
        module: Atom::known("erlang"),
        function: Atom::known("nodes"),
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
/// `backtrace_depth`, `fullsweep_after`, and `trace_control_word` accept
/// the full `u32` range. Values that fit in `i32` encode as `Term::Integer`;
/// values above `i32::MAX` encode as `Term::BigInt` (SMALL_BIG_EXT on the
/// wire).
///
/// `schedulers_online`, `dirty_cpu_schedulers_online`, and
/// `outstanding_system_requests_limit` have OTP-level caps at or below
/// `i32::MAX` and return `Err(SystemInfoError::FlagValueOverflow)` for
/// values above that bound.
///
/// Reference: `erts/preloaded/src/erlang.erl::system_flag/2`, lines 9912-9975.
pub fn encode_system_flag_call(flag: &SystemFlag) -> Result<RpcEnvelope, SystemInfoError> {
    let flag_atom = Term::Atom(Atom::known(flag.flag_name()));
    let value_term = system_flag_value_to_term(flag)?;
    Ok(RpcEnvelope {
        module: Atom::known("erlang"),
        function: Atom::known("system_flag"),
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
                    Some(name) => atoms.push(Term::Atom(Atom::known(name))),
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
        other => Ok(Term::Atom(Atom::known(
            other
                .atom_name()
                .expect("non-Multi filter must have atom_name"),
        ))),
    }
}

/// Convert the value portion of a `SystemFlag` to its wire term.
///
/// `BacktraceDepth` and `FullsweepAfter` are declared `non_neg_integer()` in
/// the OTP spec and accept values above `i32::MAX`. Values that fit in `i32`
/// encode as `Term::Integer`; larger values encode as `Term::BigInt`
/// (SMALL_BIG_EXT on the wire). The other `u32` flags have OTP-level caps
/// at or below `i32::MAX` and are guarded by `u32_to_flag_i32`.
fn system_flag_value_to_term(flag: &SystemFlag) -> Result<Term, SystemInfoError> {
    let term = match flag {
        SystemFlag::BacktraceDepth(n) => u32_to_nonneg_integer_term(*n),
        SystemFlag::FullsweepAfter(n) => u32_to_nonneg_integer_term(*n),
        SystemFlag::MinHeapSize(n) | SystemFlag::MinBinVHeapSize(n) => {
            Term::Integer(u32_to_flag_i32(*n, flag.flag_name())?)
        }
        SystemFlag::MaxHeapSize(value) => max_heap_size_to_term(value),
        SystemFlag::SchedulerWallTime(b) => {
            Term::Atom(Atom::known(if *b { "true" } else { "false" }))
        }
        SystemFlag::MicrostateAccounting(a) => Term::Atom(Atom::known(a.atom_name())),
        SystemFlag::SchedulersOnline(n) => Term::Integer(u32_to_flag_i32(*n, flag.flag_name())?),
        SystemFlag::DirtyCpuSchedulersOnline(n) => {
            Term::Integer(u32_to_flag_i32(*n, flag.flag_name())?)
        }
        SystemFlag::MultiScheduling(s) => Term::Atom(Atom::known(s.atom_name())),
        SystemFlag::OutstandingSystemRequestsLimit(n) => {
            Term::Integer(u32_to_flag_i32(*n, flag.flag_name())?)
        }
        SystemFlag::TraceControlWord(n) => u32_to_nonneg_integer_term(*n),
        SystemFlag::TimeOffsetFinalize => Term::Atom(Atom::known("finalize")),
    };
    Ok(term)
}

fn max_heap_size_to_term(value: &MaxHeapSize) -> Term {
    match value {
        MaxHeapSize::Size(size) => u64_to_nonneg_integer_term(*size),
        MaxHeapSize::Options(options) => max_heap_size_options_to_term(options),
    }
}

fn max_heap_size_options_to_term(options: &MaxHeapSizeOptions) -> Term {
    let mut pairs = vec![(
        Term::Atom(Atom::known("size")),
        u64_to_nonneg_integer_term(options.size),
    )];
    for (name, value) in [
        ("kill", options.kill),
        ("error_logger", options.error_logger),
        ("include_shared_binaries", options.include_shared_binaries),
    ] {
        if let Some(value) = value {
            pairs.push((
                Term::Atom(Atom::known(name)),
                Term::Atom(Atom::known(if value { "true" } else { "false" })),
            ));
        }
    }
    Term::Map(pairs)
}

/// Encode a `non_neg_integer()` u32 flag value as the most compact integer term.
///
/// Delegates to [`u64_to_nonneg_integer_term`]: values that fit in
/// `i32` use `Term::Integer`; values above `i32::MAX` use `Term::BigInt`
/// with little-endian base-256 digits (SMALL_BIG_EXT on the wire). OTP's
/// `system_flag/2` BIF accepts both shapes for flags declared
/// `non_neg_integer()` (`backtrace_depth`, `fullsweep_after`,
/// `trace_control_word`).
fn u32_to_nonneg_integer_term(n: u32) -> Term {
    u64_to_nonneg_integer_term(u64::from(n))
}

/// Guard a u32 flag value against overflow into i32.
///
/// Used for flags whose OTP-level contract caps the accepted range at or
/// below `i32::MAX` (`min_heap_size`, `min_bin_vheap_size`, scheduler
/// counts, and the outstanding system request limit). Values above
/// `i32::MAX` are rejected rather than silently wrapped to a negative
/// integer on the wire.
fn u32_to_flag_i32(n: u32, flag: &'static str) -> Result<i32, SystemInfoError> {
    i32::try_from(n).map_err(|_| SystemInfoError::FlagValueOverflow { flag, value: n })
}

/// Encode a non-negative `u64` as the most compact integer term.
///
/// Values that fit in `i32` use `Term::Integer`; larger values use
/// `Term::BigInt` with the minimal little-endian base-256 digit string
/// (SMALL_BIG_EXT on the wire). OTP's external-term reader normalizes
/// a bignum magnitude that fits a native small integer, so peers see
/// the same value that was set. Used for `max_heap_size`, whose
/// accepted range and reported previous policies exceed `u32`.
fn u64_to_nonneg_integer_term(n: u64) -> Term {
    match i32::try_from(n) {
        Ok(i) => Term::Integer(i),
        Err(_) => {
            let mut digits = n.to_le_bytes().to_vec();
            while digits.last() == Some(&0) {
                digits.pop();
            }
            Term::BigInt(BigInt {
                sign: Sign::Positive,
                digits,
            })
        }
    }
}
