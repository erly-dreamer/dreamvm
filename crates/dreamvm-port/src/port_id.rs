//! Port identity generator.
//!
//! `PortIdGenerator` issues monotonically-increasing local port IDs as
//! `erly_symbols::Port` values per ADR 0004.  Identity lives in
//! `erly-symbols`; DREAM wraps it in `dreamvm_term::Port` for in-VM packing
//! but does not fork the identity type.
//!
//! The creation counter is 0, matching OTP's local-encoding fast path (ADR
//! 0012). Standalone tables use `nonode@nohost`; a VM supplies its actual node
//! name and shares the resulting generator across its schedulers.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use erly_symbols::{Atom, Port as ErlPort};

/// Generator for local `erly_symbols::Port` identifiers.
///
/// Clones share one atomic sequence, so every scheduler in a VM can allocate
/// from the same node-wide ID space while retaining its own port table.
///
/// OTP: port IDs on a single node are drawn from a strictly increasing
/// counter in `erl_port.c`.  DREAM mirrors this with a simple `AtomicU64`.
#[derive(Clone)]
pub struct PortIdGenerator {
    next_id: Arc<AtomicU64>,
    node: Atom,
}

impl PortIdGenerator {
    /// Create a generator for `node`.
    pub fn new(node: Atom) -> Self {
        Self {
            next_id: Arc::new(AtomicU64::new(1)),
            node,
        }
    }

    /// Create a generator for the local `nonode@nohost` node.
    ///
    /// Port IDs start at 1 (0 is reserved as a sentinel / unset value in
    /// several OTP data structures).
    pub fn local() -> Self {
        let node = Atom::from_utf8(b"nonode@nohost").expect("nonode@nohost is a valid ASCII atom");
        Self::new(node)
    }

    /// Issue the next unique `erly_symbols::Port`.
    ///
    /// Uses `Ordering::Relaxed` because uniqueness depends only on the atomic
    /// modification order; allocating an ID does not publish other state.
    pub fn next(&self) -> ErlPort {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        ErlPort::new(self.node.clone(), id, 0)
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique_and_increasing() {
        let id_gen = PortIdGenerator::local();
        let a = id_gen.next();
        let b = id_gen.next();
        let c = id_gen.next();
        assert!(a.id() < b.id(), "ids must be increasing");
        assert!(b.id() < c.id(), "ids must be increasing");
        assert_ne!(a, b);
        assert_ne!(b, c);
    }

    #[test]
    fn clones_share_one_id_sequence() {
        let first = PortIdGenerator::local();
        let second = first.clone();
        assert_eq!(first.next().id(), 1);
        assert_eq!(second.next().id(), 2);
        assert_eq!(first.next().id(), 3);
    }

    #[test]
    fn node_is_nonode() {
        let id_gen = PortIdGenerator::local();
        let p = id_gen.next();
        assert_eq!(p.node().as_str(), "nonode@nohost");
    }

    #[test]
    fn creation_is_zero() {
        let id_gen = PortIdGenerator::local();
        let p = id_gen.next();
        assert_eq!(p.creation(), 0);
    }
}
