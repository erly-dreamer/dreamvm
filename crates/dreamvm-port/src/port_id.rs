//! Port identity generator.
//!
//! `PortIdGenerator` issues monotonically-increasing numeric port IDs. The
//! owning [`dreamvm_term::VmIdentityDomain`] turns those numbers into
//! provenance-bearing port terms; the counter has no node-name authority.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Generator for local numeric port identifiers.
///
/// Clones share one atomic sequence, so every scheduler in a VM can allocate
/// from the same node-wide ID space while retaining its own port table.
///
/// OTP: port IDs on a single node are drawn from a strictly increasing
/// counter in `erl_port.c`. DREAM mirrors this with a simple `AtomicU64`.
#[derive(Clone)]
pub struct PortIdGenerator {
    next_id: Arc<AtomicU64>,
}

impl PortIdGenerator {
    /// Create a generator whose first issued ID is one.
    pub fn new() -> Self {
        Self {
            next_id: Arc::new(AtomicU64::new(1)),
        }
    }

    /// Issue the next unique numeric port ID.
    ///
    /// Uses `Ordering::Relaxed` because uniqueness depends only on the atomic
    /// modification order; allocating an ID does not publish other state.
    pub fn next(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }
}

impl Default for PortIdGenerator {
    fn default() -> Self {
        Self::new()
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
        let id_gen = PortIdGenerator::new();
        let a = id_gen.next();
        let b = id_gen.next();
        let c = id_gen.next();
        assert!(a < b, "ids must be increasing");
        assert!(b < c, "ids must be increasing");
        assert_ne!(a, b);
        assert_ne!(b, c);
    }

    #[test]
    fn clones_share_one_id_sequence() {
        let first = PortIdGenerator::new();
        let second = first.clone();
        assert_eq!(first.next(), 1);
        assert_eq!(second.next(), 2);
        assert_eq!(first.next(), 3);
    }
}
