//! Port identity generator.
//!
//! `PortIdGenerator` issues monotonically-increasing local port IDs as
//! `erly_symbols::Port` values per ADR 0004.  Identity lives in
//! `erly-symbols`; DREAM wraps it in `dreamvm_term::Port` for in-VM packing
//! but does not fork the identity type.
//!
//! The local node atom used here is `nonode@nohost` -- the same sentinel
//! used by `PidGenerator` for single-node v0.3 deployments.  The creation
//! counter is 0, matching OTP's local-encoding fast path (ADR 0012).

use std::sync::atomic::{AtomicU64, Ordering};

use erly_symbols::{Atom, Port as ErlPort};

/// Generator for local `erly_symbols::Port` identifiers.
///
/// The emitted IDs are monotonically increasing per generator instance.
/// At v0.3 there is one generator per process (single-scheduler); at v0.4+
/// each scheduler pool will own one generator, coordinated by an atomic
/// counter or shard split.
///
/// OTP: port IDs on a single node are drawn from a strictly increasing
/// counter in `erl_port.c`.  DREAM mirrors this with a simple `AtomicU64`.
pub struct PortIdGenerator {
    next_id: AtomicU64,
    node: Atom,
}

impl PortIdGenerator {
    /// Create a generator for the local `nonode@nohost` node.
    ///
    /// Port IDs start at 1 (0 is reserved as a sentinel / unset value in
    /// several OTP data structures).
    pub fn local() -> Self {
        let node = Atom::from_utf8(b"nonode@nohost").expect("nonode@nohost is a valid ASCII atom");
        Self {
            next_id: AtomicU64::new(1),
            node,
        }
    }

    /// Issue the next unique `erly_symbols::Port`.
    ///
    /// Uses `Ordering::Relaxed` for the fetch-and-increment: at v0.3 the
    /// single-scheduler owns the generator exclusively, so no cross-thread
    /// ordering is required.  Upgrade to `SeqCst` or a per-shard counter when
    /// multi-scheduler support lands at v0.4+.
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
