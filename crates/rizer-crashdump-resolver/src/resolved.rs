//! The `ResolvedTerm` output type.
//!
//! A fully-materialised Erlang term in which every reachable
//! `HeapPointer` has been chased and replaced by its value. Distinct
//! from `TermValue` so consumers cannot conflate "what the parser saw"
//! with "what the resolver produced."

/// A term whose `HeapPointer` references have been chased.
///
/// The variants mirror `rizer_crashdump::TermValue` for already-materialised
/// data. The trailing three variants (`Cycle`, `Unresolved`, `DepthCut`) are
/// typed markers for the three ways a pointer chase can terminate without
/// producing a value.
///
/// See `docs/crates/rizer-crashdump-resolver.md` for the full rationale
/// behind the distinct-enum design choice.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, PartialEq)]
pub enum ResolvedTerm {
    /// Resolved atom.
    Atom(String),
    /// Small integer, fits in `i64`.
    SmallInt(i64),
    /// Bignum carried verbatim from the dump's textual representation.
    BigInt(String),
    /// Float carried verbatim from the dump's textual representation.
    Float(String),
    /// `nil` / empty list.
    Nil,
    /// Cons cell with resolved head and tail.
    Cons(Box<ResolvedTerm>, Box<ResolvedTerm>),
    /// Tuple with resolved elements.
    Tuple(Vec<ResolvedTerm>),
    /// Map as a flat list of resolved `(key, value)` pairs.
    Map(Vec<(ResolvedTerm, ResolvedTerm)>),
    /// Hash-map trie node (`MapData::HashHead` / `MapData::HashNode`).
    /// Each element is a resolved sub-term -- either a leaf k/v pair, a
    /// nested sub-node pointer that the resolver chased, or a depth/cycle
    /// marker if the chase terminated. Faithful trie reconstruction (the
    /// bitmap-driven walk in `crashdump_viewer.erl::expand_term/3`) is
    /// deferred; consumers wanting flat `(key, value)` semantics walk the
    /// elements themselves.
    HashMapNode {
        /// Resolved elements in source order.
        elements: Vec<ResolvedTerm>,
    },
    /// External-encoding pid.
    Pid {
        /// Node-id integer (a-component of `<a.b.c>`).
        node: u32,
        /// Pid id integer (b-component).
        id: u32,
        /// Pid serial integer (c-component).
        serial: u32,
    },
    /// External-encoding port.
    Port {
        /// Node-id integer.
        node: u64,
        /// Port id.
        id: u64,
    },
    /// Resolved binary bytes.
    Binary(Vec<u8>),
    /// External-format payload not further decoded. Contents are the raw
    /// bytes after base64 decode.
    ExternalFormat(Vec<u8>),
    /// Diagnostic string the dump emitted in place of a term it could not
    /// encode. Carried through verbatim from `TermValue::InfoString`.
    ///
    /// Distinct from `DepthCut` and `Unresolved`: this is a dump-level
    /// diagnostic, not a resolver-level marker.
    InfoString(String),
    /// The pointer at `addr` was reached again during this resolve call.
    /// The second occurrence is rendered as `Cycle` rather than looped
    /// infinitely. The address is preserved so consumers can correlate
    /// cycles with the heap region they live in.
    ///
    /// Note: with `follow_shared = true` (the default), post-order popping
    /// means a literal referenced twice in a tuple will materialise twice,
    /// not collapse to `Cycle`. `Cycle` under `follow_shared = true` means
    /// a genuine structural cycle in the heap data.
    Cycle {
        /// The address that forms the cycle.
        addr: u64,
    },
    /// No heap entry is registered at `addr`. Distinct from `Cycle`: this
    /// address was never seen, not visited again. Common causes: a dump
    /// that did not capture the literal area or a binary section that the
    /// dump did not emit at all.
    ///
    /// Distinct from `Truncated`: `Unresolved` means the address itself
    /// was never registered; `Truncated` means the address resolved to a
    /// binary section but the cited `offset + size` slices past the
    /// section's byte span.
    Unresolved {
        /// The address that had no registered entry.
        addr: u64,
    },
    /// A binary-bearing entry at `addr` was found, but the cited slice
    /// (`offset..offset + size`) extends past the section's byte span.
    /// This is the truncation shape: the address registered, but the bytes
    /// the dump promised were not all captured.
    ///
    /// Distinct from `Unresolved`: the pointer chase succeeded, only the
    /// slice it points into is incomplete. Consumers that need to
    /// distinguish "missing pointer registration" from "truncated bytes"
    /// can match on the two variants directly rather than guess from
    /// context.
    Truncated {
        /// The address whose binary section was truncated.
        addr: u64,
        /// The offset into the binary section the dump cited.
        offset: u64,
        /// The size the dump cited; together with `offset`, slices past
        /// the available byte span at `addr`.
        size: u64,
    },
    /// Resolution stopped at the configured maximum depth. The pointer
    /// remains pointed-to but unfollowed; consumers can re-resolve from
    /// `addr` with a deeper budget.
    DepthCut {
        /// The address that was not followed due to depth exhaustion.
        addr: u64,
    },
    /// A flat-map's `keys` field resolved to something other than a
    /// tuple. OTP's `crashdump_viewer.erl::parse_heap_term/4` for the
    /// `"Mf"` (flatmap) tag guards on `is_tuple(Keys)` and propagates
    /// the resolved value verbatim when the guard fails (lines
    /// 2934-2946). Mirror that here: surface the resolved-but-non-tuple
    /// term as `IncompleteMap` rather than fabricating a one-element
    /// map keyed on the offending value -- the latter coerces
    /// "resolution did not complete" into "this is the key/value layout"
    /// and silently loses the fact that the dump was truncated or
    /// otherwise incomplete.
    IncompleteMap {
        /// The resolved-but-non-tuple key term. Carried so the consumer
        /// can distinguish an `Unresolved` keys pointer (most common
        /// truncation shape) from a `DepthCut` or other resolved-but-
        /// degenerate shape.
        keys: Box<ResolvedTerm>,
        /// The (unresolved-side) values, each resolved independently.
        /// Preserved so consumers retain the partial information.
        values: Vec<ResolvedTerm>,
    },
}
