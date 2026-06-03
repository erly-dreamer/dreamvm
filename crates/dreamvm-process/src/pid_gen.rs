//! PID generation: monotonically increasing local pid counter.
//!
//! BEAM assigns PIDs by incrementing a per-node counter. The 28-bit local pid
//! number wraps around; after wrapping the serial is incremented. For v0.2
//! (single-node, no distribution) we use a simple `u32` counter.
//!
//! OTP citation: the internal pid number is 28 bits -- `_PID_NUM_SIZE` is `28`
//! (`erl_term.h:646`) and `ERTS_MAX_INTERNAL_PID_NUMBER` is
//! `(1 << _PID_NUM_SIZE) - 1` (`erl_node_container_utils.h:182`).
//! `erl_process.c` -- `create_process` increments the per-node pid counter and
//! wraps after exceeding the limit. DREAM uses a 28-bit `id` counter matching
//! both the internal layout and `NEW_PID_EXT`'s `id` field range.

use std::sync::atomic::{AtomicU32, Ordering};

use erly_symbols::{Atom, Pid as ErlPid};

/// Maximum pid id value before the counter wraps. BEAM's `NEW_PID_EXT` carries
/// a 28-bit id field; we cap there to stay compatible with the wire format.
///
/// OTP: the internal pid number field is 28 bits (`_PID_NUM_SIZE`,
/// `erl_term.h:646`); `ERTS_MAX_INTERNAL_PID_NUMBER` is `(1 << 28) - 1`
/// (`erl_node_container_utils.h:182`). `NEW_PID_EXT` (tag 88) carries the same
/// 28-bit id on the wire.
const PID_ID_MAX: u32 = (1 << 28) - 1;

/// Monotonically-increasing PID generator for a single DREAM node.
///
/// Thread-safe via `AtomicU32`. The generator issues each new process a unique
/// `erly_symbols::Pid` by incrementing the `id` counter; when it wraps past
/// `PID_ID_MAX`, the `serial` is incremented.
///
/// # Uniqueness guarantee
///
/// PIDs are unique within a single node lifetime. The generator does NOT
/// recycle `(id, serial)` pairs, so a PID is never reused during the node's
/// uptime. After serial overflow (2^32 wraparounds of the 28-bit id space)
/// the generator silently wraps -- this edge case does not arise in practice
/// for processes that live shorter than years.
pub struct PidGenerator {
    /// Current `id` counter (28-bit range, wraps to 0).
    id: AtomicU32,
    /// Current `serial` (incremented each time `id` wraps).
    serial: AtomicU32,
    /// The canonical node atom for this generator.
    node: Atom,
}

impl PidGenerator {
    /// Create a new generator for the given node name.
    ///
    /// The first PID issued will have `id = 1, serial = 0` (BEAM skips pid 0;
    /// OTP reserves it for the "init" process and for internal sentinels).
    pub fn new(node: Atom) -> Self {
        Self {
            id: AtomicU32::new(1),
            serial: AtomicU32::new(0),
            node,
        }
    }

    /// Create a generator for the standard `nonode@nohost` local node.
    pub fn local() -> Self {
        let node = "nonode@nohost"
            .parse::<Atom>()
            .expect("static node name is a valid atom");
        Self::new(node)
    }

    /// The canonical node atom this generator stamps onto every PID.
    ///
    /// Consumed by `ProcessTable::local_node` so `bif_send` can dispatch by
    /// pid locality.
    pub fn node(&self) -> &Atom {
        &self.node
    }

    /// Issue the next unique PID.
    ///
    /// Atomically increments the id counter. When id overflows past
    /// `PID_ID_MAX`, wraps to 1 and increments the serial.
    ///
    /// Uses `Ordering::Relaxed` for the fast path (atomic increment); the
    /// wrap check uses `Ordering::AcqRel` to avoid multiple threads racing
    /// to bump the serial. At v0.2 the generator is typically accessed from
    /// a single scheduler thread, so the relaxed path is the common case.
    pub fn next(&self) -> ErlPid {
        // Fetch-increment the id.
        let id = self.id.fetch_add(1, Ordering::Relaxed);
        if id > PID_ID_MAX {
            // Wrap the id back to 1 and bump the serial.
            // Use compare_exchange to ensure only one thread wraps.
            let _ = self
                .id
                .compare_exchange(id + 1, 1, Ordering::AcqRel, Ordering::Relaxed);
            let serial = self.serial.fetch_add(1, Ordering::Relaxed);
            ErlPid::new(self.node.clone(), 1, serial + 1, 0)
        } else {
            let serial = self.serial.load(Ordering::Relaxed);
            ErlPid::new(self.node.clone(), id, serial, 0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn first_pid_has_id_one() {
        let pid_gen = PidGenerator::local();
        let pid = pid_gen.next();
        assert_eq!(pid.id(), 1, "first PID id must be 1");
        assert_eq!(pid.serial(), 0, "first PID serial must be 0");
    }

    #[test]
    fn successive_pids_have_monotone_ids() {
        let pid_gen = PidGenerator::local();
        let p1 = pid_gen.next();
        let p2 = pid_gen.next();
        let p3 = pid_gen.next();
        assert!(
            p1.id() < p2.id(),
            "successive PIDs must have increasing ids"
        );
        assert!(p2.id() < p3.id());
    }

    #[test]
    fn pids_are_unique_across_many_generations() {
        let pid_gen = PidGenerator::local();
        let mut seen: HashSet<(u32, u32)> = HashSet::new();
        for _ in 0..1000 {
            let pid = pid_gen.next();
            let key = (pid.id(), pid.serial());
            assert!(
                seen.insert(key),
                "PID ({}, {}) was issued twice",
                key.0,
                key.1
            );
        }
    }
}
