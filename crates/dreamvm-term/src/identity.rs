//! In-VM wrappers over `erly_symbols` identity types.
//!
//! Per ADR 0004, these wrappers carry any DREAM-specific data layout
//! needed internally while delegating identity semantics to the
//! canonical `erly-symbols` types. Equality, ordering, and hashing
//! are defined on the wrapped canonical value.
//!
//! Each wrapper is `#[repr(transparent)]` over its inner type because
//! the layouts match -- the wrappers add no extra fields in v0.1.
//! Future phantom-typed extensions (e.g. multi-tenant partitioning)
//! may change this; the repr attribute will be revisited then.

pub use erly_symbols::NodeName;

/// In-VM wrapper around `erly_symbols::Pid`.
///
/// Identity semantics delegate to the canonical `erly_symbols::Pid`.
/// The wrapper exists so DREAM can evolve its internal pid layout
/// (e.g. a local-scheduler fast path) without forking the canonical
/// identity type (ADR 0004).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(transparent)]
pub struct Pid(pub erly_symbols::Pid);

impl Pid {
    /// Construct an in-VM `Pid` from a canonical `erly_symbols::Pid`.
    pub fn new(inner: erly_symbols::Pid) -> Self {
        Self(inner)
    }

    /// The canonical pid.
    pub fn inner(&self) -> &erly_symbols::Pid {
        &self.0
    }

    /// Unwrap to the canonical pid.
    pub fn into_inner(self) -> erly_symbols::Pid {
        self.0
    }
}

impl From<erly_symbols::Pid> for Pid {
    fn from(p: erly_symbols::Pid) -> Self {
        Self(p)
    }
}

impl From<Pid> for erly_symbols::Pid {
    fn from(p: Pid) -> Self {
        p.0
    }
}

/// The node-wide unique-reference counter.
///
/// Every reference minted anywhere in a DREAM node -- `make_ref/0`,
/// process monitors / `spawn_monitor`, and timer refs -- draws from this
/// single 64-bit space so that no two live refs are ever byte-identical.
///
/// # Why one counter
///
/// `nonode@nohost` refs all share node and creation 0, so their identity
/// reduces to the id-word triple alone. When `make_ref/0`, monitor refs,
/// and timer refs each ran their own counter starting at 1, early in a
/// node's life they minted byte-identical refs across spaces. That is
/// silent corruption on the `gen_server` path: a `make_ref/0` call tag and
/// a monitor ref both flow through the same mailbox and are matched against
/// each other in `receive` clauses, so a colliding pair lets a
/// `{'DOWN', Ref, ...}` be mistaken for a call reply (or vice versa). A
/// single source guarantees global uniqueness and dissolves the hazard.
///
/// OTP mints refs from a per-scheduler counter (`erl_node_tables.c` /
/// `erl_process.h` `erts_make_ref_in_array`); DREAM uses one global atomic
/// because the node-drive loop is single-threaded. `Relaxed` ordering is
/// sufficient: each `fetch_add` returns a distinct value regardless of
/// inter-thread visibility, which is all uniqueness requires.
static REF_COUNTER: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(1);

/// Draw the next globally-unique reference counter value.
///
/// Returns a fresh `u64` shared across all ref spaces in the node. Callers
/// that need the OTP wire shape split it into id words via
/// [`ref_counter_words`]. The counter starts at 1 so the first ref's low
/// word is non-zero, matching historical behaviour.
pub fn next_ref_counter() -> u64 {
    REF_COUNTER.fetch_add(1, core::sync::atomic::Ordering::Relaxed)
}

/// Split a unique 64-bit ref counter into the two 32-bit id words OTP's
/// `NEWER_REFERENCE_EXT` wire format expects (`ids[0]` = low, `ids[1]` =
/// high).
///
/// This is a pure presentation split of an already-unique value: distinct
/// counters always map to distinct `(lo, hi)` pairs, including across the
/// `u32::MAX` boundary, so there is no carry race. The third id word is
/// always 0 (regular refs use 3 words since OTP 24; 5 words are reserved
/// for alias-pid-refs).
pub fn ref_counter_words(counter: u64) -> (u32, u32) {
    (counter as u32, (counter >> 32) as u32)
}

/// In-VM wrapper around `erly_symbols::Ref`.
///
/// Identity semantics delegate to the canonical `erly_symbols::Ref`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct Ref(pub erly_symbols::Ref);

impl Ref {
    /// Construct an in-VM `Ref` from a canonical `erly_symbols::Ref`.
    pub fn new(inner: erly_symbols::Ref) -> Self {
        Self(inner)
    }

    /// The canonical ref.
    pub fn inner(&self) -> &erly_symbols::Ref {
        &self.0
    }

    /// Unwrap to the canonical ref.
    pub fn into_inner(self) -> erly_symbols::Ref {
        self.0
    }
}

impl From<erly_symbols::Ref> for Ref {
    fn from(r: erly_symbols::Ref) -> Self {
        Self(r)
    }
}

impl From<Ref> for erly_symbols::Ref {
    fn from(r: Ref) -> Self {
        r.0
    }
}

/// In-VM wrapper around `erly_symbols::Port`.
///
/// Identity semantics delegate to the canonical `erly_symbols::Port`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(transparent)]
pub struct Port(pub erly_symbols::Port);

impl Port {
    /// Construct an in-VM `Port` from a canonical `erly_symbols::Port`.
    pub fn new(inner: erly_symbols::Port) -> Self {
        Self(inner)
    }

    /// The canonical port.
    pub fn inner(&self) -> &erly_symbols::Port {
        &self.0
    }

    /// Unwrap to the canonical port.
    pub fn into_inner(self) -> erly_symbols::Port {
        self.0
    }
}

impl From<erly_symbols::Port> for Port {
    fn from(p: erly_symbols::Port) -> Self {
        Self(p)
    }
}

impl From<Port> for erly_symbols::Port {
    fn from(p: Port) -> Self {
        p.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    /// The lo/hi split of the ref counter must be injective across the
    /// `u32::MAX` boundary -- the exact place a per-word two-counter scheme
    /// could mint a duplicate or skip via a non-atomic carry. A single 64-bit
    /// counter split this way never collides: distinct counters -> distinct
    /// `(lo, hi)`.
    #[test]
    fn ref_counter_words_are_distinct_across_u32_boundary() {
        let around = u32::MAX as u64;
        let mut seen = HashSet::new();
        for c in (around - 3)..=(around + 3) {
            let words = ref_counter_words(c);
            assert!(
                seen.insert(words),
                "ref_counter_words collided at counter={c}: {words:?}"
            );
        }
        // Spot-check the exact boundary values.
        assert_eq!(ref_counter_words(u32::MAX as u64), (u32::MAX, 0));
        assert_eq!(ref_counter_words(u32::MAX as u64 + 1), (0, 1));
        assert_eq!(ref_counter_words(u32::MAX as u64 + 2), (1, 1));
    }

    /// `next_ref_counter` is the single node-wide source: successive draws are
    /// strictly increasing and never repeat. (The cross-space collision
    /// regression lives in `dreamvm-bif-erlang`, where all three minting
    /// surfaces are reachable; this pins the shared source in isolation.)
    #[test]
    fn next_ref_counter_is_strictly_increasing_and_unique() {
        let mut seen = HashSet::new();
        let mut prev = next_ref_counter();
        assert!(seen.insert(prev));
        for _ in 0..10_000 {
            let n = next_ref_counter();
            assert!(n > prev, "next_ref_counter not increasing: {n} <= {prev}");
            assert!(seen.insert(n), "next_ref_counter repeated value {n}");
            prev = n;
        }
    }
}
